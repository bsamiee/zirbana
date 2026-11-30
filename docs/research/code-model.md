# [CODE_MODEL]

Inventory of `crates/types`, `crates/document`, and `crates/providers` as of 2026-11-29, every line of 27 files read (4,236 lines with manifests), for the rebuild that removes the `tofu` route and holds each name to its field. Crate members were checked in `~/.cargo/registry/src` at the versions `Cargo.lock` pins: `petgraph` 0.8.3, `oci-spec` 0.10.0, `bytesize` 2.7.0, `nutype` 0.8.0, `serde_with` 3.25.0. A finding marked inferred rests on reading, not a run.

## [01]-[FILES]

| [INDEX] | [PATH]                                 | [LINES] | [DOES]                                                               | [DESIGN]         | [VERDICT] | [REASON]                                                            |
| :-----: | :------------------------------------- | ------: | :------------------------------------------------------------------- | :--------------- | :-------: | :------------------------------------------------------------------ |
|  [01]   | `crates/types/Cargo.toml`              |      33 | Manifest                                                             | None             |   Keep    | Rows match readers                                                  |
|  [02]   | `crates/types/src/lib.rs`              |      30 | Modules and exports                                                  | None             |  Rebuild  | Exports follow the regrouping of `identity.rs` and `category.rs`    |
|  [03]   | `crates/types/src/category.rs`         |      70 | `Category`, `Slot`, `Served`, hosted `Form`                          | 02.5, 06.3       |  Rebuild  | Vendor list split across three crates, `Form` mixes categories      |
|  [04]   | `crates/types/src/host.rs`             |      30 | `Os`, `Supervisor`, `Scope`                                          | 18.2, 19         |   Keep    | Small closed sets, each read                                        |
|  [05]   | `crates/types/src/identity.rs`         |     464 | Text rules, keys, folders, variables, `Id<KIND>`, `Part`, role names | 02.2, 02.3       |  Rebuild  | One file of five concepts, duplicated macro, PostgreSQL facts in it |
|  [06]   | `crates/types/src/keep.rs`             |     361 | `Keep`, `Ready`, `Probe`, `Http`, `Stop`, `Lifetime`                 | 18.1 to 18.5     |   Keep    | Sound typed model; two small fixes                                  |
|  [07]   | `crates/types/src/measure.rs`          |      82 | `Duration`, `Days`, `Size` over jiff and bytesize                    | 02.1             |   Keep    | Grammar owned by its crates                                         |
|  [08]   | `crates/types/src/refusal.rs`          |     320 | `Rule`, `Row`, `Subject`, `Field`, `By`, `Refusal`, grouping helpers | 02.5             |  Rebuild  | Dead variant, text-typed subjects, release-limit words, helpers     |
|  [09]   | `crates/types/src/registry.rs`         |     170 | `Registry`, `DOCKER_AUTH_CONFIG` decode                              | 23.7             |   Keep    | Correct; shadowed name and a host check by a fake reference         |
|  [10]   | `crates/types/src/role.rs`             |      62 | `x-zirbana` roles of the description                                 | 03.2             |   Keep    | One builder transform; module derived from tag text                 |
|  [11]   | `crates/types/src/secret.rs`           |      26 | `Generated`, `Secret`                                                | 22.5, 22.6       |  Rebuild  | Credential as nested text arrays shaped by Terraform providers      |
|  [12]   | `crates/types/src/tagged.rs`           |     279 | `Tagged`, `ExternallyTagged`, `Text`, `Strict`, `read`               | 02.1             |   Keep    | Needed strict decode; STANDARD names it `Object`                    |
|  [13]   | `crates/document/Cargo.toml`           |      32 | Manifest                                                             | None             |   Keep    | `url` row out of order                                              |
|  [14]   | `crates/document/src/lib.rs`           |     121 | `Document`, `Schema`, `decoded`, `DocumentError`                     | 02, 04.1         |  Rebuild  | Linear lookup, decode refusals as text, duplicated macro            |
|  [15]   | `crates/document/src/app.rs`           |     370 | `App`, `Source`, `Setting`, `Process`, `Need`, app rules             | 05, 04.6         |  Rebuild  | Tuple-shaped rule code, forwarding helper, coined names             |
|  [16]   | `crates/document/src/environment.rs`   |     576 | `Environment`, `Machine`, `Instance`, `Place`, `Route`, rules        | 02.4, 04.3, 04.4 |  Rebuild  | 35-line rule function, tuple returns, hand graph index              |
|  [17]   | `crates/document/src/local.rs`         |     365 | `Local`, `Container`, `Daemon`, programs, folders, users             | 04.1, 18, 19     |  Rebuild  | Three path grammars, two argv shapes, three limit shapes            |
|  [18]   | `crates/document/src/request.rs`       |     334 | `Request` and its option types, `holds`, `shared`                    | 02.1, 03.2, 05.3 |  Rebuild  | Hand `Serialize`, `holds` over non-bucket forms, lost error source  |
|  [19]   | `crates/document/src/slots.rs`         |      75 | `Network`, `Member`, `Capacity`, `Zone`, `Bucket`, slot rule         | 04.2, 04.7       |  Rebuild  | Vendor slots apart from their vendor files                          |
|  [20]   | `crates/providers/Cargo.toml`          |      18 | Manifest                                                             | None             |  Rebuild  | Description names provider resources the crate no longer maps       |
|  [21]   | `crates/providers/src/lib.rs`          |      27 | `serves`, `credential` per `Form`                                    | 06.3             |  Rebuild  | Central matches every new vendor edits                              |
|  [22]   | `crates/providers/src/backblaze.rs`    |      16 | `B2`, credential names                                               | 04.7, 09.6       |  Rebuild  | Credential names of the Terraform provider                          |
|  [23]   | `crates/providers/src/cloudflare.rs`   |      36 | `Zone`, `R2`, API base, R2 region and endpoint                       | 04.7, 09.5       |  Rebuild  | Client facts stay; credential shape changes                         |
|  [24]   | `crates/providers/src/digitalocean.rs` |     331 | `Server`, hand-copied size and region lists                          | 04.7             |  Rebuild  | 300 names copied by hand, no refresh path                           |
|  [25]   | `crates/providers/src/doppler.rs`      |       5 | Credential name                                                      | 22.6             |  Rebuild  | Doppler's form sits in `types`, its file holds one constant         |
|  [26]   | `crates/providers/src/tailscale.rs`    |       3 | Credential names                                                     | 15.1             |  Rebuild  | Tailnet value sits in `document`, its file holds one constant       |

Verdicts: 8 keep, 19 rebuild, 0 delete.

## [02]-[FINDINGS]

### [02.1]-[TYPES]

`category.rs`:
- `crates/types/src/category.rs:46` — `Form` holds two hosted values of different categories (`CloudflareR2` for object storage, `DopplerProject` for the secret store), so every function over `Form` answers for both, as `holds` does at `crates/document/src/request.rs:290`
- `crates/types/src/category.rs:44-55` — vendor descriptions and builder roles of Cloudflare and Doppler sit in the lowest crate, while their served slot sits in `crates/providers/src/lib.rs:6` and Tailscale, DigitalOcean, and B2 slots in `crates/document/src/slots.rs`: a new vendor edits three crates, against ARCHITECTURE 06.5 rule [03]
- `crates/types/src/category.rs:58-60` — `Display` of `Form` serializes into the formatter, a second route to the tag text serde already owns (inferred acceptable, `strum` `IntoStaticStr` with the same rename states it once)
- `crates/types/src/category.rs:12-22` — `Category` holds 9 of the 17 categories of DESIGN 06.1, `Mail` among them with no `Request` variant reaching it (`crates/document/src/request.rs:112-124`)
- `crates/types/src/category.rs:24` and `crates/document/src/request.rs:112` — two mappings into `Category` (from `Part`, from `&Request`) over one set of words

`identity.rs`:
- `crates/types/src/identity.rs:1-464` — one file holds text rules (`Name`, `Domain`, `Host`, `Key`, `Folder`, `VariableName`, `ContainerVariable`), identities (`Id<KIND>`, `ZoneId`, `ProcessReference`, `Owner`, `Thing`), `Part`, PostgreSQL role suffixes, and Python keywords; its name covers one of them
- `crates/types/src/identity.rs:56-80`, `:403-410` — `EngineRole`, `ENGINE_ROLE_SUFFIX` (a `const` loop finding the longer of `_owner` and `_mover`), and `engine_role` are PostgreSQL facts of `catalog` and `planner`, reached through `migrator` and `mover` of `crates/planner/src/share.rs:216-219`, which forward to it
- `crates/types/src/identity.rs:68-71`, `:135-155`, `:158-160` — `binary_search` over three hand-sorted lists, no check holding the order; a `match` over `&str` states the same sets with no order to keep (inferred)
- `crates/types/src/identity.rs:228-248` — `text!` writes a string `JsonSchema`, as `described!` does at `crates/document/src/lib.rs:99-107`: two macros of one job
- `crates/types/src/identity.rs:310-316` — every `Refusal` variant listed to discard a domain refusal and refuse at `Rule::Zone`, repeated at `crates/document/src/environment.rs:288-294`; the lint form is met, the repeat is the defect
- `crates/types/src/identity.rs:343-354` — `Thing` names placeable things, while `Subject::Thing` (`crates/types/src/refusal.rs:121`) names any identity: one word for two concepts
- `crates/types/src/identity.rs:371-389` — `Thing::word` splits on `:`, parses the kind, then `Id::from_str` splits and parses again

`keep.rs`:
- `crates/types/src/keep.rs:274` — `word == "notify"` decides a variant by text compare
- `crates/types/src/keep.rs:281` and `crates/document/src/request.rs:275` — two private codecs both named `Stated`
- `crates/types/src/keep.rs:20` — `Command` is `NEVec<String>`, beside `CommandLine { program, arguments }` at `crates/document/src/local.rs:143`: two shapes of one argument vector

`measure.rs`:
- `crates/types/src/measure.rs:68` — the `u64::MAX` guard catches bytesize's saturation, and a fraction of a byte (`'1.5 B'`) truncates in silence through `(v * u) as u64` of `bytesize-2.7.0/src/parse.rs:23-26` (inferred from that source)

`refusal.rs`:
- `crates/types/src/refusal.rs:220` — `Field::Window` has no reader in any crate or test
- `crates/types/src/refusal.rs:127`, `:135`, `:137`, `:187` — `Subject::Variable { name: String }`, `Subject::Program(String)`, `Subject::Image(String)`, and `Field::Program(String)` hold text where `VariableName`, `Program`, and `Reference` exist
- `crates/types/src/refusal.rs:277`, `:279` — `By::Unformed(&'static str)` names a member as text, `By::Capacity(i32)` a count as a signed integer
- `crates/types/src/refusal.rs:240-265` — `Cluster`, `Copies`, `Choice`, `Changed` are words of this release's missing features, each read once; they leave as each feature arrives
- `crates/types/src/refusal.rs:27`, `:94` — `Rule::Unit` and `Rule::Queue` are rules over a store key and a record shape, not text a document holds, against DESIGN 02.2's table
- `crates/types/src/refusal.rs:300-320` — `grouped` and `repeated` are collection helpers in the refusal module; `repeated` overlaps `duplicates` of `crates/document/src/lib.rs:83-90`, and callers wrap each value as `[v]` to fit `grouped` (`crates/resolver/src/lib.rs:53`, `crates/document/src/app.rs:347`)
- DESIGN 02.5 `By::Postgres` has no variant

`registry.rs`:
- `crates/types/src/registry.rs:30` — a host is validated by parsing `"{host}/zirbana"` as a reference, since `oci-spec` keeps `split_domain` private (`oci-spec-0.10.0/src/distribution/reference.rs:339`)
- `crates/types/src/registry.rs:33-41` — the eight `ParseError` variants listed again at `crates/document/src/local.rs:355-363`
- `crates/types/src/registry.rs:82` — inner `enum Key` shadows the crate's own exported `Key`
- `crates/types/src/registry.rs:79-138` — one 60-line `from_str` holding three types and two closures

`role.rs`:
- `crates/types/src/role.rs:56-59` — a builder's module comes from splitting its serde tag at `.`, so the module of a vendor builder is decided by text rather than stated by its vendor

`secret.rs`:
- `crates/types/src/secret.rs:25` — `Secret::Credential(&'static [&'static [&'static str]])` holds alternative sets of variable names untyped, each set copied from a Terraform provider's environment lookup (`DIGITALOCEAN_TOKEN` or `DIGITALOCEAN_ACCESS_TOKEN`, `TAILSCALE_API_KEY` or an OAuth pair); with `tofu` removed, the engine's own vendor client reads one name per credential, typed `VariableName`
- `crates/types/src/secret.rs:11` — `Generated` is an adjective naming the kinds of generated secret

`tagged.rs`:
- `crates/types/src/tagged.rs:81` — a NUL refusal enters serde as `custom` text, so every decode refusal reaches `DocumentError::Shape` as a string and no caller reads its `Rule` (tests compare text prefixes, `tests/src/document.rs:94-98`)
- `crates/types/src/tagged.rs:96` — `Strict` is what `docs/STANDARD.md:205` calls `Object` of `types`

### [02.2]-[DOCUMENT]

`lib.rs`:
- `crates/document/src/lib.rs:53` — `Document::environment` finds by linear search, read per name by its callers
- `crates/document/src/lib.rs:56` — `bucketed` names whether stored state takes the bucket form with a coined participle
- `crates/document/src/lib.rs:71-81` — decode stops at serde's first fault and check then accumulates; DESIGN 02.4 promises accumulation for check alone, and CUE and Pkl report every decode fault (section 03)

`app.rs`:
- `crates/document/src/app.rs:205` — `variable` forwards to `VariableName::from`
- `crates/document/src/app.rs:122-129` — `Need` holds `variable` beside `variables`, one letter apart, and `variables: Vec<(Property, VariableName)>`, a tuple list where a map keyed by `Property` states it
- `crates/document/src/app.rs:267` — `stated.instance.1` reads a member through a tuple position of `catalog`'s `Interface`
- `crates/document/src/app.rs:331-363` — `names` builds `(name, [((Option<retention>, Option<objects>), owner, receives)])`, four levels of closure and `match`, past the nesting limit of three
- `crates/document/src/app.rs:92-106` — `Source` takes a hand `Tagged` and a hand `SourceTag` because `Base` of `catalog` is flattened into it; `Request` repeats the pattern with `RequestTag` (`crates/document/src/request.rs:68-93`)
- `crates/document/src/app.rs:187-200` — `Pinned` and `Pulled` (`crates/document/src/local.rs:277-287`) both wrap `referenced` for one image grammar
- `crates/document/src/app.rs:228-269` — `given` rewrites a request's structure folder by cloning it into a `Cow`, a resolved value computed in the check crate

`environment.rs`:
- `crates/document/src/environment.rs:440-474` — `broken` is one 35-line function holding seven rule groups and an `unzip` of tuples
- `crates/document/src/environment.rs:547-576` — `routes` returns `(Vec<(&Route, ZoneId, Option<Domain>)>, Vec<Refusal>)`, read as `routed.0.target`, `routed.1`, `routed.2`
- `crates/document/src/environment.rs:429-435` — the daemon graph keeps a hand `positions` map from ids to indexes; `petgraph`'s `DiGraphMap` under feature `graphmap` (`petgraph-0.8.3/Cargo.toml:75`) keys nodes by id, and `tarjan_scc` reads it alike
- `crates/document/src/environment.rs:479` — `runs.contains(app)` searches the `apps` list linearly per lookup
- `crates/document/src/environment.rs:403-414` — `answered` derives a route's host (`auth`, `<label>-<subdomain>`), a resolver default held in the check crate
- `crates/document/src/environment.rs:43-52`, `:204` — `Move` decodes and reaches `Placed` of `crates/resolver/src/instances.rs:114`, and `crates/planner/src/plan.rs:272` discards it: a stated field no stage honors or refuses (inferred from those reads)
- `crates/document/src/environment.rs:154-155` — the empty-weekday refusal prints `"[]"` as found text

`local.rs`:
- `crates/document/src/local.rs:299-352` — `directory`, `rooted`, `ended`, `bare` are a path grammar beside `inside` of `crates/types/src/identity.rs:180` and `HttpPath` of `crates/types/src/keep.rs:145`: three hand path rules
- `crates/document/src/local.rs:184-200` — `Bare` and `Absolute` are two newtypes of one shape, each a `Cow` with `Deref`
- `crates/document/src/local.rs:255-262`, `:44-51`, `crates/document/src/app.rs:158-165` — limits take three shapes: `Limits { memory, cpus, files }`, `Docker { cpus, memory }`, and `Process` fields `memory`, `cpus`, `gpus`
- `crates/document/src/local.rs:22-25` — `DockerStart` holds `Login` alone, a second enum beside `Start` of `crates/types/src/keep.rs:43`
- `crates/document/src/local.rs:267` — the `expect` reason names `json-file`'s `max-file`, while the field prints `maxFiles`
- `crates/document/src/local.rs:249` — `Binary::File` holds its path as `String`

`request.rs`:
- `crates/document/src/request.rs:95-110` — six identical `collect_map` arms; serde's derive writes unit variants as words and newtype variants as one key, so a derive with the default queue written as `queue` states the rest
- `crates/document/src/request.rs:286-292` — `holds(Form::DopplerProject)` answers bucket options for a secret store; `holds` is `pub` with no reader outside the schema transform, where DESIGN 03.2 says the resolver's refusal reads it
- `crates/document/src/request.rs:326` — `map_err(|_| refused())` drops `url::ParseError`, the form `docs/STANDARD.md:101` refuses with a typed closure parameter
- `crates/document/src/request.rs:181-186` — a named queue beside a `database` is refused at decode as `Unhonored`, turned into serde text
- `crates/document/src/request.rs:126-258` — `Objects`, `Stream`, `Queue`, `Receive`, `Identity` options sit in `document`, while `Postgres` options sit in `catalog` (ARCHITECTURE 06.2 places a request's options in its member's file)

`slots.rs`:
- `crates/document/src/slots.rs:10-63` — `Network`, `Capacity`, `Zone`, and `Bucket` carry vendor descriptions and builder roles away from their vendor files
- `crates/document/src/slots.rs:22-26` — `Member` holds `Rustfs` alone, the one non-default member

`Cargo.toml`:
- `crates/document/Cargo.toml:28` — `url` sits between the two `zirbana-*` rows

### [02.3]-[PROVIDERS]

- `crates/providers/src/digitalocean.rs:26-329` — 298 sizes and 16 regions copied by hand, no `xtask` reads them again; DESIGN 04.7 states the lists come from `GET /v2/sizes` and `GET /v2/regions`
- `crates/providers/src/digitalocean.rs:19`, `:22` — `size` and `region` are unchecked `String`, refused by DigitalOcean at planning as DESIGN 04.7 rules; the `Text` NUL rule does not apply to them
- `crates/providers/src/lib.rs:6-19` — `serves` and `credential` are central matches over `Form`; each vendor file holds a `CREDENTIAL` constant, and the facts of one vendor sit in four places
- `crates/providers/src/doppler.rs:1-5`, `crates/providers/src/tailscale.rs:1-3` — files of one constant, their vendor's value types in `types` and `document`
- `crates/providers/src/backblaze.rs:6`, `crates/providers/src/tailscale.rs:3`, `crates/providers/src/digitalocean.rs:6` — credential names are each Terraform provider's
- `crates/providers/src/cloudflare.rs:11-36` — `API`, `REGION` (`auto`), and `endpoint` are client facts `store` reads (`crates/store/src/bucket.rs:130`, `:153-156`) and survive the `tofu` removal
- `crates/providers/Cargo.toml:5` and ARCHITECTURE 02.4, 06.2 row [08] — "typed vendor values to provider resources" and "provider's version and lock hashes" describe a mapping the crate does not hold

### [02.4]-[NAMES]

Names a consumer sees reach `zirbana.schema.json` and every generated builder (`packages/javascript/zirbana/src/generated/zirbana.ts:349`, `:556`):

| [INDEX] | [NAME]                   | [AT]                                     | [FAULT]                                      |
| :-----: | :----------------------- | :--------------------------------------- | :------------------------------------------- |
|  [01]   | `Steady`                 | `crates/document/src/app.rs:177`         | Coined, a process's `keep`                   |
|  [02]   | `Objects`                | `crates/document/src/request.rs:130`     | Broad, a bucket request's options            |
|  [03]   | `Named`                  | `crates/document/src/request.rs:208`     | Broad, a named queue alone                   |
|  [04]   | `Serve`                  | `crates/document/src/environment.rs:211` | Verb as type, an entry of `serves`           |
|  [05]   | `On`                     | `crates/document/src/environment.rs:264` | Preposition as type, a placement target      |
|  [06]   | `Thing`                  | `crates/types/src/identity.rs:343`       | Broad, and a second meaning in `Subject`     |
|  [07]   | `Form`                   | `crates/types/src/category.rs:46`        | Hosted form values alone under DESIGN's word |
|  [08]   | `DockerStart`            | `crates/document/src/local.rs:22`        | One-variant enum beside `Start`              |
|  [09]   | `Setting::Plain`         | `crates/document/src/app.rs:141`         | Variant spelled apart from its tag `setting` |
|  [10]   | `Capacity::Digitalocean` | `crates/document/src/slots.rs:40`        | Vendor spelled apart from DigitalOcean       |

Functions named as past participles, the form the naming memory refuses, with the verb or noun each takes: `decoded`, `broken`, `kept`, `given`, `answered`, `listed`, `serving`, `placing`, `homed`, `grouped`, `repeated`, `holds`, `holding`, `worded`, `retained`, `redirected`, `referenced`, `registered`, `named`, `keyed`, `hosted`, `domained`, `contained`, `labelled`, `doubled`, `dotted`, `rooted`, `ended`. Two functions share `named` (`crates/types/src/identity.rs:103`, `crates/document/src/app.rs:370`).

### [02.5]-[TESTS]

Tests of the three crates sit in `tests/src`, the crates' harnesses off:
- `tests/src/document.rs:94-98` — compares a refusal's text prefix, the cost of decode refusals entering serde as text
- `tests/src/document.rs:51-59` — a valid name kept as written restates `Name`'s constructor, with no fault a person could make that another case misses
- `tests/src/identity.rs`, `tests/src/vendors.rs` — cases name the fault and its path, and stay

## [03]-[PEERS]

| [INDEX] | [PEER_DESIGN]                                                                    | [SOURCE]                                        | [CHANGES]                                                                                                                                        |
| :-----: | :------------------------------------------------------------------------------- | :---------------------------------------------- | :----------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Package schema stating each vendor's resources, config, and secrets in one place | `peers-engine.md` 01.2 [02], 03.3 Pulumi bridge | `providers` vendor files own forms, served slot, credential, known names; `types/category.rs`, `providers/lib.rs`, `document/slots.rs` read them |
|  [02]   | Known names compiled from the vendor's own source, a patch where reality differs | `peers-engine.md` 03.2 [05], 03.3 distilled     | `providers/src/digitalocean.rs` lists written by `xtask` from DigitalOcean's API                                                                 |
|  [03]   | Closed records refusing at a field path, every fault reported                    | `peers-engine.md` 01.3 Pkl and CUE              | `types/src/tagged.rs` keeps strict decode; decode refusals stay typed, `document/src/lib.rs`                                                     |
|  [04]   | Language surface derived from typed attributes on host types                     | `peers-engine.md` 01.3 Aspire                   | `types/src/role.rs` takes a builder's module from its vendor, not from tag text                                                                  |
|  [05]   | Request apart from the recipe per resource type                                  | `peers-engine.md` 04.3 Radius and Score         | `Form` per category, so `holds` is total over object storage forms alone (`document/src/request.rs`)                                             |
|  [06]   | Product words mapped to a provider's fields, refusals before apply               | `peers-engine.md` 03.3                          | `providers` keeps `server({ size, region })` as its own words whichever vendor route the owner settles                                           |
|  [07]   | Kubernetes field errors of one shared kind set                                   | DESIGN 02.5                                     | `Refusal` keeps one variant per relation; `By` loses release-limit words                                                                         |

## [04]-[GAPS]

DESIGN promises the scope lacks:
- 04.7: machine modules `aws`, `azure`, `google`, `incus` (`server`) have no file in `providers` and no `Capacity` variant
- 06.3: hosted forms `neon.postgres()`, `aiven.cache()`, `cloudflare.tunnel()` have no `Form` variant
- 05.3, 06.1: requests `clickhouse` and `mail`, and categories analytical, embedded, telemetry, backup, secrets, DNS, and edge, are absent from `Request` and `Category`
- 04.1: root field `displayName` is absent from `Document`
- 04.4: environment field `oncall` is absent from `Environment`
- 03.2: `holds` feeds the description role alone, and no resolver refusal reads it
- 02.5: `By::Postgres` is absent
- 04.7: known names are not read from each vendor's list

## [05]-[JUDGMENT]

Sound base, rebuilt in place. The type model is the product's strongest code: identities typed by kind through const generics, `nutype` text checked at construction, one `Refusal` per relation with typed subjects, `Keep` and `Container` taking resolved fields as type parameters, and strict decode that keeps every field's path. The faults are of placement and shape: `identity.rs` and `refusal.rs` hold unrelated concepts, one vendor's facts sit in three crates, the check pass reads as tuple chains and long functions, path and limit grammars repeat, names reaching the SDKs are coined, and `providers` carries Terraform-era credential names and hand-copied lists. A whole rewrite would rebuild the same type model; the rebuild regroups files, folds duplicates into one type each, renames, and moves each vendor's facts into its own file.
