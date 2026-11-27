# [ENVIRONMENT]

Facts for the last slices of phase [03] of `STANDARD.md` section 06, the environment slice and the vendors slice, read on 2026-11-24 before either is written: the forms the two landed slices fixed, what a document holds for each field of the environment slice under those forms, which rules a document alone can break and which need the catalog, a vendor, or state, the lines behind each gap of `research/shapes.md` section 07 that the environment slice meets, how four peers shape the same things, every argument of the newest Terraform provider resource behind each vendor value, and what each slice needs from the other. Files read: `CLAUDE.md`, `STANDARD.md`, `BRIEF.md`, and `SHAPE.md` whole, `DESIGN.md` sections 02 to 07, 08.3, 11, 13, and 16, `ARCHITECTURE.md` sections 01 to 04 and 06 to 09, `research/shapes.md` and `research/resolver.md` whole, every file of `crates/types/src`, `crates/resolver/src/lib.rs`, `crates/codegen/src/description.rs`, `crates/codegen/src/typescript/builders.rs`, `xtask/src/lib.rs`, `tests/src/local.rs`, `tests/src/apps.rs`, and the generated module `packages/javascript/zirbana/src/generated/zirbana.ts`, each at commit `1e20140`, where uncommitted work in `crates/types` that another agent holds open was not read. Provider schemas come from `tofu providers schema -json` of OpenTofu 1.13.10 over the six providers at their newest releases, fetched from `registry.opentofu.org`, and validators, defaults, and variables from each provider's source at that tag. Peers were read from source at their newest tags. A citation is `FILE:line`, where `SHAPE`, `DESIGN`, `BRIEF`, `ARCH`, and `STANDARD` are the files of `docs`, `shapes` and `resolver` are those files of `docs/research` cited by section and row, a code path is cited from the repository root, and a source outside it is `<owner>/<repo>@<tag>:<path>:<line>`. This file records facts and decides nothing: no row closes a gap, picks a reading, or proposes a type. Citations into `crates/types/src/app.rs`, `account.rs`, `document.rs`, `environment.rs`, and `local.rs`, and bare line numbers of those files, read the tree at `9bcbca3`, before commit `77f5231` moved them to `crates/document/src`.

## [01]-[LANDED_FORMS]

What the container and daemon slice and the app slice fixed, which a later slice copies, and where each form meets the environment slice:

| [INDEX] | [FORM]                                                                                                       | [SOURCE]                                                                     | [WHERE_IT_MEETS_THIS_SLICE]                                                                                                                     |
| :-----: | :----------------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | A document holds what its writer stated and no default, and the resolver applies each default                | DESIGN:1256, `crates/types/src/keep.rs:3`                                    | `hosting`, `scheduling`, `on`, `servers`, and `backup` stay absent when unstated, and `'self'`, `'machine'`, and "its one machine" are resolved |
|  [02]   | An identity is `<kind>:<name>`, the kind part of the type `Id<const KIND: Kind>`                             | DESIGN:1257, `crates/types/src/identity.rs:34-62`                            | `Kind` holds `App`, `Container`, `Daemon` alone (identity.rs:38-42)                                                                             |
|  [03]   | The name inside an identity passes the name rule, which refuses `.`, `:`, capitals, and `_`                  | `crates/types/src/identity.rs:16-21`, DESIGN:1249                            | `<app>.<key>`, a process path, and a domain fail `Id<KIND>` as written                                                                          |
|  [04]   | A builder takes the name of what it makes by position and prints its identity                                | `crates/codegen/src/description.rs:289-298`, `local.rs:43-47`                | `machine(name, …)`, `environment(name, …)`, and `instance(member, name, …)` each take a name by position                                        |
|  [05]   | A field whose shape is an identity takes the thing's value in a builder and prints its `id`, in a list alike | `crates/codegen/src/typescript/builders.rs:49-70, 113-126`, `zirbana.ts:389` | The value referred reaches the document only where another field holds it whole                                                                 |
|  [06]   | A map never holds a reference: its items are typed with `referred` false                                     | `crates/codegen/src/typescript/builders.rs:61`                               | The values of `set(app, {...})` are plain                                                                                                       |
|  [07]   | A thing referred must be declared in its own list, else `Refusal::Unresolved`                                | `crates/types/src/refusal.rs`, decision [387]                                | Its text names the scope that does not hold the subject: "which <scope> does not hold"                                                          |
|  [08]   | One identity repeated in one list is refused per kind, and two kinds can share one name                      | `crates/types/src/refusal.rs`, decisions [158], [387]                        | `Refusal::Duplicate` names each scope or subject that states it, a machine in two environments by the backend                                   |
|  [09]   | A value with forms is tagged by its builder's name: a bare word where it takes no field, else one key        | DESIGN:1258, `crates/types/src/app.rs:3`, `description.rs:276-285`           | The generator takes a one-key record as tagged only where the key equals the builder's name                                                     |
|  [10]   | A closed set is a Rust enum of words, lowercase or kebab-case                                                | `crates/types/src/keep.rs:33-56`, `local.rs:110-117`                         | `hosting`, `scheduling`                                                                                                                         |
|  [11]   | Text with a grammar is a type that refuses with a `Rule` and keeps the text as written                       | `crates/types/src/keep.rs:113-149`, `app.rs:158-167`                         | A domain, a host label, a path, an address                                                                                                      |
|  [12]   | Every shape refuses an unknown field, and a map refuses a repeated key                                       | `crates/types/src/local.rs:15, 54-56`, `app.rs:34-47`                        | `on` of a container in `local` is refused at `local.containers[0].on` because no such field exists (`tests/src/local.rs:131`)                   |
|  [13]   | An empty list equals a list left out                                                                         | `tests/src/apps.rs:306-312`                                                  | `"machines": []` decodes as no machine                                                                                                          |
|  [14]   | Rules across fields run after decode, every refusal joined, each a variant naming its subject                | `crates/document/src/document.rs`, `crates/types/src/refusal.rs`             | Each rule takes a variant per relation, and a new rule a new one only for a relation none states (decision [387])                               |
|  [15]   | The resolver takes the document and plain values (`Os`), and returns resources or every refusal              | `crates/resolver/src/lib.rs:10-25`, DESIGN:1265                              | Refusals a supervisor forces sit there, built per field and supervisor (`lib.rs:27-38`)                                                         |
|  [16]   | The interface description is `schema_for!(Document)`, derived from `types` alone                             | `xtask/src/lib.rs:58`, `xtask/Cargo.toml`                                    | A field of `Document` cannot hold a type of `providers` or `catalog`, which name `types` (ARCH:439-442)                                         |
|  [17]   | `Document` holds `schema`, `backend`, `local`, `apps`, and refuses every other key                           | `crates/types/src/document.rs:28-43`                                         | `account`, `machines`, and `environments` are refused at the root today                                                                         |

## [02]-[ENVIRONMENT_SLICE]

What a document holds for each field under the forms of section 01, each rule a document alone can break, and each rule that reads the catalog, a vendor, or state. "No refusal named" marks a rule the specs state with no refusal.

### [02.1]-[ACCOUNT]

| [INDEX] | [FIELD]      | [DOCUMENT_HOLDS]                                                                | [DOCUMENT_ALONE]                                                       | [CATALOG_VENDOR_OR_STATE]                                                        | [SOURCE]                         |
| :-----: | :----------- | :------------------------------------------------------------------------------ | :--------------------------------------------------------------------- | :------------------------------------------------------------------------------- | :------------------------------- |
|  [01]   | `account`    | An object of six fields, absent for `local` alone                               | An environment with machines and no `store`, no refusal named          | None                                                                             | SHAPE:89-95, 109, 110, DESIGN:94 |
|  [02]   | `repository` | One vendor value, `github.repository({ visibility, merge })`, tagged by builder | None                                                                   | GitHub's answer at apply, and the repository's name, which no sketch draws       | SHAPE:90, DESIGN:94              |
|  [03]   | `zones`      | A list of zone values, each holding a domain                                    | One domain twice, and a domain outside its grammar                     | Cloudflare's answer, and the account a zone belongs to                           | SHAPE:91, 86                     |
|  [04]   | `network`    | One vendor value, `tailscale.tailnet()`, which takes no field                   | Placement across machines with no `network`, stated "at planning"      | None                                                                             | SHAPE:92, 106, 314, DESIGN:526   |
|  [05]   | `secrets`    | One vendor value, `doppler.project(name)`                                       | A vendor value or an owned machine with no `secrets`, no refusal named | A credential or a machine key missing from the store                             | SHAPE:93, 107, 266, DESIGN:1075  |
|  [06]   | `store`      | One vendor value, `backblaze.b2(bucket)`                                        | An environment with machines and no `store`, no refusal named          | The bucket exists before any unit, made by a person                              | SHAPE:94, 109, DESIGN:1078       |
|  [07]   | `registry`   | No vendor value drawn                                                           | `'cluster'` with no `registry`, no refusal named                       | `'cluster'` is refused by a plan until step [08] of `ARCHITECTURE.md` section 08 | SHAPE:111, DESIGN:583, 885       |

- A vendor's credential sits in the secret store under its provider's own variable name, and no field of `account` repeats it (SHAPE:108, DESIGN:1231)
- Section 05 shows which provider needs a value that is no credential: Cloudflare's account id for a zone and a bucket, and a repository's name

### [02.2]-[MACHINE_AND_SSH]

| [INDEX] | [FIELD]                 | [DOCUMENT_HOLDS]                                                                           | [DOCUMENT_ALONE]                                          | [CATALOG_VENDOR_OR_STATE]                                     | [SOURCE]                        |
| :-----: | :---------------------- | :----------------------------------------------------------------------------------------- | :-------------------------------------------------------- | :------------------------------------------------------------ | :------------------------------ |
|  [01]   | Name                    | `"id": "machine:<name>"`, where `Kind` holds no `machine` today                            | One machine name twice, and a machine in two environments | None                                                          | SHAPE:105, 152, 582, DESIGN:149 |
|  [02]   | Capacity                | One vendor value or one `ssh` value, tagged by builder: `ssh` or the vendor builder's name | A value of neither form                                   | A plan or a region its vendor rejects, by the vendor's answer | SHAPE:49, 58, 102, 103, 197     |
|  [03]   | `ssh.host`              | Text: an IP address or a host name, the form unstated                                      | Text outside the grammar the slice states                 | Reachability, read by the `ssh` driver                        | SHAPE:248, shapes 06[26]        |
|  [04]   | `ssh.user`              | Text: a user holding passwordless sudo                                                     | Text outside the grammar the slice states                 | Passwordless sudo, read on the machine                        | SHAPE:248, 267, DESIGN:522      |
|  [05]   | Key of an owned machine | Nothing: it sits in the secret store by machine name                                       | None                                                      | The key missing from the store                                | SHAPE:266, DESIGN:150           |

- SHAPE:582 prints a machine as `{ "id": "machine:web", "form": { "hetzner": { "size", "region" } } }`, at the document's root
- SHAPE:197 calls the second argument "capacity", and `forms` of an environment names the hosted form of a part (SHAPE:135), so `form` is one word for two concepts where rule [04] of `SHAPE.md` section 02 asks for one (SHAPE:50)
- No field states an SSH port, a host key, or a jump host: `ssh({ host, user })` holds two fields (SHAPE:103, 248)

### [02.3]-[ENVIRONMENT]

| [INDEX] | [FIELD]      | [DOCUMENT_HOLDS]                                                                | [DOCUMENT_ALONE]                                                                                                                | [CATALOG_VENDOR_OR_STATE]                                                                            | [SOURCE]                                    |
| :-----: | :----------- | :------------------------------------------------------------------------------ | :------------------------------------------------------------------------------------------------------------------------------ | :--------------------------------------------------------------------------------------------------- | :------------------------------------------ |
|  [01]   | Name         | `"id": "environment:<name>"`                                                    | One name twice, and a name of `local` (gap [13])                                                                                | None                                                                                                 | SHAPE:116, 585                              |
|  [02]   | `machines`   | Machine references, `["machine:web"]`, or machine values (section 02.6)         | A machine in two environments                                                                                                   | None                                                                                                 | SHAPE:117, 152, 585                         |
|  [03]   | `on`         | `"machine:<name>"`, absent when unstated                                        | A machine outside `machines`, several machines under `'machine'` with no `on`, and `on` under `'cluster'`                       | None                                                                                                 | SHAPE:118, 309, 310, 315, resolver 04.2[01] |
|  [04]   | `hosting`    | `"self"` or `"vendor"`, absent when unstated                                    | None                                                                                                                            | Two vendors of the backend that offer one category, or none                                          | SHAPE:119, 132, 157, 158                    |
|  [05]   | `scheduling` | `"machine"` or `"cluster"`, absent when unstated                                | None                                                                                                                            | `'cluster'` refused by a plan until step [08]                                                        | SHAPE:120, 133, DESIGN:583                  |
|  [06]   | `servers`    | Machine references                                                              | A machine outside `machines`, an even count, and `servers` under `'machine'`, no refusal named for the last                     | `'cluster'` refused until step [08]                                                                  | SHAPE:134, 317, DESIGN:556                  |
|  [07]   | `forms`      | Form values, each tagged by its builder (`r2`)                                  | Two form values from one builder                                                                                                | The category each form serves, two forms for one category, and a form whose category no app asks for | SHAPE:121, 135, DESIGN:185, 199             |
|  [08]   | `members`    | Member values, each tagged by its builder (`rustfs`), a bare word with no field | Two values from one builder                                                                                                     | The category of each member, two members of one category, and the default it replaces                | SHAPE:122, 136, 159                         |
|  [09]   | `backup`     | One vendor value of a store, `backblaze.b2(bucket)`                             | None                                                                                                                            | No `backup` with a stateful instance: a plan warns. A major upgrade with no `backup`: refused        | SHAPE:123, 137, 160, DESIGN:428, 451        |
|  [10]   | `instances`  | Instance rows (section 02.4)                                                    | One member and name twice                                                                                                       | Instances derived from requests, and an explicit one replacing the derived                           | SHAPE:124, 138, 147-150                     |
|  [11]   | `apps`       | App references, `["app:portfolio"]`                                             | An app the backend does not declare                                                                                             | None                                                                                                 | SHAPE:139, 146                              |
|  [12]   | `place`      | Place rows (section 02.4)                                                       | A machine outside `machines`, and a process of an app `apps` leaves out                                                         | None                                                                                                 | SHAPE:140, resolver 04.2[02], [03]          |
|  [13]   | `routes`     | Route rows (section 02.4)                                                       | A zone outside `account.zones`, a target outside the environment, a process with no `port`, and two routes of one host and path | Derived routes, from one process with a port and one zone                                            | SHAPE:141, 320, resolver 04.2[04]-[06]      |
|  [14]   | `settings`   | Set rows (section 02.4)                                                         | An app `apps` leaves out, a key the app does not state, and a key of a `secret()`                                               | A `secret()` with no value in the store                                                              | SHAPE:142, 336, 340, 342                    |
|  [15]   | `containers` | Container values, as `local` holds them, with `on`                              | Each rule of `local`: an identity twice, an ephemeral container that restarts                                                   | `ephemeral` and `expiring` under `'cluster'`, and each `keep` value Docker cannot honor              | SHAPE:143, 276, 281, DESIGN:974             |
|  [16]   | `daemons`    | Daemon values, as `local` holds them, with `on`                                 | Each rule of `local`: an identity twice, a user under user scope, an `after` the environment does not declare                   | Each value systemd or launchd cannot honor, on the host `on` names                                   | SHAPE:144, DESIGN:620, 672-679              |

- Rules a document alone can break that the specs place "at planning": several machines under `'machine'` with no `on` (SHAPE:310), placement across machines with no `network` (SHAPE:314), and replicas of a routed process on two machines under `'machine'` (SHAPE:313), the last once derived routes are known
- Rules under `'cluster'` run at check from the cluster step, and a plan refuses a stated `'cluster'` until then (decision [156])
- Under `'cluster'` check refuses a daemon no `place` row places (decision [155]) and an `ephemeral` or `expiring` lifetime ([159])
- `on` and `servers` left the document (decisions [623], [637])
- `scope` of a daemon defaults to `'system'` on a machine (DESIGN:672), so `user` under user scope breaks only where a writer states `'user'`, as `local` checks today (`crates/types/src/local.rs:148-151`)
- `start: 'boot'` under user scope is refused on a Mac alone (DESIGN:631), and a named environment's machines are Linux (DESIGN:478), so that refusal stays with `local`

### [02.4]-[ROWS]

| [INDEX] | [ROW]                         | [DOCUMENT_HOLDS]                                                     | [DOCUMENT_ALONE]                                                                      | [CATALOG_VENDOR_OR_STATE]                                                                         | [SOURCE]                          |
| :-----: | :---------------------------- | :------------------------------------------------------------------- | :------------------------------------------------------------------------------------ | :------------------------------------------------------------------------------------------------ | :-------------------------------- |
|  [01]   | `instance` member             | A member word, `postgres`, from a builder passed uncalled (gap [03]) | None                                                                                  | A word the catalog does not name, and a member other than the one `members` gives its category    | SHAPE:124, resolver 04.2[11]      |
|  [02]   | `instance` name               | A name, `'main'`, whose identity form is not drawn (gap [01])        | One member and name twice in one environment                                          | None                                                                                              | SHAPE:124, 138                    |
|  [03]   | `instance` `on`               | `"machine:<name>"`                                                   | A machine outside `machines`                                                          | A stateful instance whose machine changes with no move stated                                     | SHAPE:124, 311, 318               |
|  [04]   | `instance` `major`            | A number, `19`                                                       | Zero                                                                                  | A major the catalog does not name or cannot upgrade from, and the catalog's major past a held one | SHAPE:151, DESIGN:449-452         |
|  [05]   | `instance` `serves`           | App references, or named request references with no identity form    | `serves` on a first instance, two instances serving one app, an app `apps` leaves out | None                                                                                              | SHAPE:150, resolver 04.2[08]-[10] |
|  [06]   | `instance` member values      | "its own values", none drawn (gap [08])                              | None                                                                                  | An option the chosen form lacks                                                                   | SHAPE:138, DESIGN:196             |
|  [07]   | `place` process               | No form drawn (gap [02])                                             | A process of an app `apps` leaves out, and a process its app does not declare         | None                                                                                              | SHAPE:291, 312                    |
|  [08]   | `place` machine               | `"machine:<name>"`                                                   | A machine outside `machines`                                                          | A port of the process already published on that machine                                           | SHAPE:291, resolver 04.2[22]      |
|  [09]   | `route` zone                  | A zone reference, whose identity form is not drawn                   | A zone outside `account.zones`                                                        | None                                                                                              | SHAPE:293, 319                    |
|  [10]   | `route` target                | A process reference or `"container:<name>"`                          | A process with no `port`, a container outside the environment                         | None                                                                                              | SHAPE:293, 294, 319               |
|  [11]   | `route` `host`, `path`        | Text, forms unstated (gap [26])                                      | Two routes of one host and path                                                       | A DNS record name the zone's vendor refuses                                                       | SHAPE:294, 319, 322               |
|  [12]   | `set` app                     | `"app:<name>"`                                                       | An app `apps` leaves out                                                              | None                                                                                              | SHAPE:336, 341                    |
|  [13]   | `set` values                  | A map of a key of that app's `settings` to text                      | A key the app does not state, a key of a `secret()`, a repeated key                   | None                                                                                              | SHAPE:336, 340, DESIGN:1262       |
|  [14]   | `on` of a container or daemon | `"machine:<name>"`, absent when unstated                             | A machine outside `machines`, and `on` in `local`                                     | None                                                                                              | SHAPE:276, 311, DESIGN:104, 679   |

- A daemon under `'cluster'` stays a systemd unit "on the node its `on` names" (SHAPE:275, DESIGN:578), its default `on` is its environment's (DESIGN:679), and an environment's `on` is refused under `'cluster'` (SHAPE:315): no line states where a daemon with no `on` lands under `'cluster'`
- `secret()` is "for one that is never written in code" (SHAPE:340), so a `set` row naming a secret's key writes a secret value in code, and no line refuses it
- `on` of a container exists in a named environment (SHAPE:276) and is refused in `local` by shape today (`tests/src/local.rs:131`), so one `Container` type with `on` moves that refusal from the shape to a rule, or `local` and an environment take two shapes

### [02.5]-[IDENTITY_SCOPE]

Within what each identity is unique, as the specs place each thing:

| [INDEX] | [KIND]                | [UNIQUE_WITHIN]                                                          | [SOURCE]                               |
| :-----: | :-------------------- | :----------------------------------------------------------------------- | :------------------------------------- |
|  [01]   | Machine               | The backend: a machine is in one environment                             | SHAPE:152, DESIGN:149                  |
|  [02]   | Environment, app      | The backend                                                              | SHAPE:96, 97                           |
|  [03]   | Daemon                | One environment: its label is `zirbana.<backend>.<environment>.<name>`   | DESIGN:701                             |
|  [04]   | Container             | Unstated beyond `local`, whose rule is per list (`identity.rs:64-73`)    | SHAPE:143, 276                         |
|  [05]   | Instance              | Unstated: environments own instances, and a writer names each (`'main'`) | SHAPE:138, DESIGN:152                  |
|  [06]   | Zone                  | Its domain, which holds `.` and so fails the name rule                   | SHAPE:86, `identity.rs:16-21`          |
|  [07]   | Unnamed request       | Its app and key, `<app>.<key>`, never printed as an id (decision [100])  | SHAPE:213, DESIGN:1257                 |
|  [08]   | Named request         | The backend, by its name (`{ "queue": { "name": "uploads" } }`)          | SHAPE:214, `tests/src/apps.rs:355-363` |
|  [09]   | Route, place, set row | No name: decision [100] gives an identity to "each thing a writer names" | DESIGN:1257                            |

### [02.6]-[WHERE_A_REFERRED_VALUE_SITS]

Under form [05] a builder prints a referred value as its id alone, so each referred kind needs one field that holds its values whole:

| [INDEX] | [KIND]        | [REFERRED_FROM]                                     | [VALUES_HELD_IN]                                                                                                                  | [SOURCE]                       |
| :-----: | :------------ | :-------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------- | :----------------------------- |
|  [01]   | Machine       | `machines`, `on`, `servers`, `place`, instance `on` | The root `machines` of SHAPE:582, which the backend builder of SHAPE:88-98 takes no field for, or an environment's own `machines` | SHAPE:117, 118, 582, 585       |
|  [02]   | App           | `apps`, `set`, `serves`                             | The backend's `apps`                                                                                                              | SHAPE:96, 139                  |
|  [03]   | Zone          | `route`                                             | `account.zones`                                                                                                                   | SHAPE:91, 293                  |
|  [04]   | Container     | `route`                                             | An environment's `containers`                                                                                                     | SHAPE:143, 294                 |
|  [05]   | Process       | `place`, `route`                                    | An app's `processes`, whose rows hold no identity (`crates/types/src/app.rs:231-242`)                                             | SHAPE:177-180, 291             |
|  [06]   | Named request | `serves`                                            | An app's `needs`, by its name                                                                                                     | SHAPE:150, 214                 |
|  [07]   | Daemon        | `after`                                             | The same list of daemons, as landed                                                                                               | `crates/types/src/local.rs:91` |

- `portfolio.processes.work` in TypeScript is the process row object a writer passed, `{ entry, port }`: the `app` builder returns `{ ...options, id, source }` (`zirbana.ts:334`), so that object holds neither its app nor its name
- The kernel holds the version alone (`packages/javascript/zirbana/src/kernel.ts:1-6`), and no generated code collects values from one field into another

## [03]-[GAPS]

Each gap of `shapes` 07 that the environment slice meets: the lines that bear on it, what each reading means for a writer and for the document, and what peers do (section 04 holds their citations).

### [03.1]-[IDENTITY_FORMS]

Gap [01]: the id form of a named request, an instance, a container, a daemon, a zone, a route, and a place row. Decision [100] fixed a container and a daemon (`container:<name>`, `daemon:<name>`) and a named request (`{ "queue": { "name" } }`, no id).

| [INDEX] | [THING]      | [READING]                                     | [WRITER]                             | [DOCUMENT]                                                                             |
| :-----: | :----------- | :-------------------------------------------- | :----------------------------------- | :------------------------------------------------------------------------------------- |
|  [01]   | Instance     | `instance:<name>`, unique per environment     | One name per instance across members | `instance(postgres, 'main')` and `instance(valkey, 'main')` in one environment collide |
|  [02]   | Instance     | An id holding the member, `<member>` and name | One name per member                  | Text outside `Id<KIND>`, whose name part refuses a separator                           |
|  [03]   | Instance     | No id: found by member and name               | Nothing changes                      | A refusal names member and name, as an unnamed request is found by app and key         |
|  [04]   | Zone         | Its domain as written, `"<domain>"`           | Passes the zone value                | A domain is no `Name`, so `Id<KIND>` does not hold it                                  |
|  [05]   | Route, place | No id, as decision [100] reads                | Nothing changes                      | A refusal names a row by its fields or its path (`environments[0].routes[1]`)          |

- Peers: Aspire validates one name across every kind (04.1[05], [06]), Radius prints a full resource id (04.2[06]), Kamal names an accessory `<service>-<accessory>` and a host by its address (04.3[05]), and Alchemy joins a namespace path and a logical id (04.4[08])

### [03.2]-[PROCESS_REFERENCE]

Gap [02]: how `portfolio.processes.work` prints. The process row holds no identity (section 02.6 [05]), and a process name is a `Name` (decision [104], DESIGN:1261).

| [INDEX] | [READING]                                                                    | [WRITER]                                                                                    | [DOCUMENT]                                                                                           |
| :-----: | :--------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------ | :--------------------------------------------------------------------------------------------------- |
|  [01]   | The `app` builder stamps each row with its app and name before it returns    | Writes `portfolio.processes.work` as drawn                                                  | An object `{ "app": "app:portfolio", "process": "work" }`, or text the name rule refuses as one `Id` |
|  [02]   | A builder taking app and process name apart, `place(portfolio, 'work', box)` | Repeats a process name as text, which rule [02] of `SHAPE.md` section 02 refuses (SHAPE:48) | The same object                                                                                      |
|  [03]   | Text `portfolio.web` or `process:portfolio.web`                              | Writes as drawn                                                                             | Refused by the landed name rule, which holds no `.`                                                  |

- SHAPE:56 states that rule [02] gives each language's compiler the check that a named thing exists, which a process name as text loses

### [03.3]-[MEMBER_WORD]

Gap [03] and contradiction [08] of `shapes` 08: `instance(postgres, 'main', ...)` passes the builder uncalled, where `rustfs()` is called (SHAPE:122, 124), and rule [05] states that no function sits in a declaration (SHAPE:51).

| [INDEX] | [READING]                                                  | [WRITER]                                | [DOCUMENT]                                                                            |
| :-----: | :--------------------------------------------------------- | :-------------------------------------- | :------------------------------------------------------------------------------------ |
|  [01]   | The kernel reads the function's own name                   | Writes `instance(postgres, …)` as drawn | `"member": "postgres"`, where JavaScript gives `postgres.name` and Python `__name__`  |
|  [02]   | The member is called, `instance(postgres(), …)`            | Calls it, as `rustfs()` is called       | A request value `{ "postgres": {} }` that holds request options, not member options   |
|  [03]   | A member value distinct from a request, as `members` holds | Calls a member builder                  | `"postgres"` as a bare word, the form [09] of section 01 gives a member with no field |

- A C# method group converts to a delegate only with a target type, so reading [01] asks the generated `Instance` builder for a delegate parameter (Unverified, section 08)
- Members and their words belong to `catalog` (ARCH:181, 406), and `types` cannot name a `catalog` type (ARCH:439-442)

### [03.4]-[MEMBER_VALUES_KEEP_LIFETIME]

Gaps [08], [09], and [10]: a member's own values under `members` and on a tuned instance, where `keep` of a self-hosted part is written, and whether `instance` takes `lifetime`.

| [INDEX] | [LINE]                                                                                                   | [SOURCE]         |
| :-----: | :------------------------------------------------------------------------------------------------------- | :--------------- |
|  [01]   | `members` names a member, which "takes its own values there"                                             | SHAPE:159        |
|  [02]   | `instances` "exists for an instance that needs its own values or its own machine"                        | SHAPE:148        |
|  [03]   | A member states "Fields a consumer can set, each marked by the forms that support it"                    | DESIGN:260       |
|  [04]   | `keep` is a field of "Daemon, container, app process, self-hosted part"                                  | DESIGN:106       |
|  [05]   | "a self-hosted container form of a part takes it", and on a hosted or embedded form it is refused        | SHAPE:272, 273   |
|  [06]   | "Lifetime belongs to an instance, never to a category", and decision [04] "Lifetime sits on an instance" | DESIGN:957, 1161 |
|  [07]   | A part instance is stable, removed by a retire mark, and removal never deletes data                      | DESIGN:963, 971  |
|  [08]   | `lifetime` is listed for "Container, sandbox" alone                                                      | DESIGN:107       |

- Reading `keep` on `instance`: a writer states it per instance, and the document holds it beside `on` and `major`, where a hosted form refuses it once the resolver knows the form (SHAPE:273)
- Reading `keep` on a member value: one value serves every instance of that member in that environment, and `members` then lists a default member to state it
- Reading `lifetime` on `instance`: DESIGN:957 is met in the document, and an `ephemeral` stateful instance meets DESIGN:971, which keeps data past a row's removal
- Reading no `lifetime` on `instance`: the lifetime of DESIGN:957 is the row the act gives (deploy, sandbox, session, test, DESIGN:959-967), as `resolver` 08[10] reads
- Peers: Aspire sets a lifetime per container resource with no environment default (04.1[11]), and Kamal states an accessory's options and restart per accessory (04.3[04])

### [03.5]-[LOCAL_AND_ITS_DOCKER]

Gaps [11], [12], and [13]: fields of `local` beyond `docker`, `containers`, and `daemons`, fields of `docker` for mounts and ports, and whether an environment can be named `local`.

- `Local` refuses every other field today (`crates/types/src/local.rs:15`, `tests/src/local.rs:120`)
- `local` "is an environment every backend has" (SHAPE:262) and "is `'machine'` on a developer computer" (DESIGN:547), and `resolver` 08[12] records that no `hosting`, `forms`, or `members` is drawn for it
- Fields an environment holds that `local` can take: `members` and `instances` for development parts (DESIGN:966), `apps` to narrow what `up` runs, and `settings` for values `exec` sets (SHAPE:381); `machines`, `on`, `servers`, `place`, and `routes` have no meaning with one implied machine and no zone
- `docker` of `local` owns "Size, mounts, and ports of a guest system, and when Docker starts" (DESIGN:490); landed `Docker` holds `cpus`, `memory`, and `start` (`local.rs:30-37`), and `start` takes every word of `Start`, `boot`, `login`, `manual`
- Colima mounts `$HOME` writable unless `--mount` says otherwise, sizes at 2 CPUs and 2 GiB, and forwards published ports alone (`research/this-computer.md` 05[01], [03], STANDARD:191)
- The name rule accepts `local` (`identity.rs:16-21`), and a daemon's label is `zirbana.<backend>.<environment>.<name>` (DESIGN:701), so a named environment `local` gives a daemon the label a daemon of `local` holds
- Reading `local` refused as an environment name: one more `Rule` or refusal at check. Reading accepted: two daemons of one label, which no line refuses

### [03.6]-[ROUTES_AND_THEIR_TARGET]

Gaps [18], [26], and [27]: a port of a container a route targets, the forms of `host` and `path` with fields for port, health path, and access policy, and what `search` of SHAPE:294 is.

| [INDEX] | [LINE]                                                                                                                         | [SOURCE]       |
| :-----: | :----------------------------------------------------------------------------------------------------------------------------- | :------------- |
|  [01]   | `route(zone, target, { host, path })` takes a zone value and a process or container value                                      | SHAPE:319      |
|  [02]   | `route(zone, search, { host: 'search' })`, with no `const search` in that sketch                                               | SHAPE:294      |
|  [03]   | `const search = part('search', { container: container('search', …), share: 'index' })`, the one `search` binding of `SHAPE.md` | SHAPE:352-355  |
|  [04]   | `container('search', { image, keep: { … ready: { http: '/health' } } })` in environment `home`                                 | SHAPE:256, 257 |
|  [05]   | Composed parts are outside the first build                                                                                     | SHAPE:358      |
|  [06]   | Routes are plain values of "hostname, port, health path, access policy"                                                        | DESIGN:298     |
|  [07]   | "A path inside one port is app code, and a path that splits one host name across processes is a declared route"                | SHAPE:322      |
|  [08]   | "Each route receives a certificate and a DNS record"                                                                           | SHAPE:323      |

- Landed `Container` holds no port (`crates/types/src/local.rs:44-61`), and its `keep.ready.http` holds an optional port for a probe alone (`keep.rs:117-122`)
- A process has `port` (`app.rs:236-237`), so a route to a process has its port, and a route to a container has none
- Reading `host` as a label under the zone: the DNS record name is that label, as Cloudflare's record `name` takes a name or `@` for the apex (section 05.3); a derived route then needs a word for the apex (`resolver` 07[16])
- Reading `host` as a whole host name: a writer repeats the zone's domain as text, and a check compares it with the zone
- Health path: a process's `keep.ready` holds one (`keep.rs:113-122`), and a health path on a route states it twice
- Access policy: identity is a category outside the first build (BRIEF:260), and forward auth is a preset of the proxy member (DESIGN:311, 324)
- Peers: Kamal's proxy states hosts, an application port of 80 by default, and a health path per role (04.3[06]), Radius takes a route's port from its destination URL or the target's computed port (04.2[10]), and Aspire puts host and path on a routing resource of the environment, never on an endpoint (04.1[08], [09])

### [03.7]-[ACCOUNT_FIELDS_AND_REGISTRY]

Gaps [37] and [38]: which fields of `account` are required, and a vendor value for `registry`.

| [INDEX] | [FIELD]      | [WHEN_A_LINE_NEEDS_IT]                                                                                  | [SOURCE]                          |
| :-----: | :----------- | :------------------------------------------------------------------------------------------------------ | :-------------------------------- |
|  [01]   | `store`      | Any environment with machines                                                                           | SHAPE:109, DESIGN:1078            |
|  [02]   | `secrets`    | Any vendor credential, the root key of stored state for a bucket store, and the key of an owned machine | SHAPE:107, 266, DESIGN:1075, 1080 |
|  [03]   | `network`    | Placement across machines                                                                               | SHAPE:106, 314                    |
|  [04]   | `zones`      | Any route, and a derived route needs exactly one                                                        | SHAPE:319, 320                    |
|  [05]   | `repository` | No line ties it to another field: the workflow file is generated whether or not it is stated            | SHAPE:781, DESIGN:1082            |
|  [06]   | `registry`   | `'cluster'`, which a plan refuses until step [08]                                                       | SHAPE:111, DESIGN:583, 885        |

- A type enters with the consumer that reads it (STANDARD:36): before the cluster step `scheduling: 'cluster'` has one consumer, the plan that refuses it by name (DESIGN:583), and `registry` has none
- No vendor value is drawn for `registry` (shapes 02.1[11]), and no registry provider was read for this file
- Peers: Alchemy's repository takes `owner` and `name` as required, and both its repository and its zone default to `retain` on removal, a zone it did not create needing `adopt(true)` (04.4[03], [11]); Kamal's tunnelled registry needs no account resource (04.3[09])

### [03.8]-[CLUSTER_SERVERS]

Gap [40]: `servers` with several machines under `'cluster'` and none stated. SHAPE:134 gives "Its one machine", SHAPE:317 "one machine implies it, and an even count is refused", and DESIGN:556 the same; no line covers three machines with no `servers`. K3s runs every control plane component in one process on one machine (DESIGN:557). Every subject sits in the document, and `'cluster'` is refused by a plan until step [08] (DESIGN:583).

### [03.9]-[FORMS_AND_MEMBERS_BY_CATEGORY]

Gaps [41] and [42]: how a form value names its category, two form values for one category, and two members of one category.

- `forms` holds `cloudflare.r2()`, "One part category takes that form, against `hosting`" (SHAPE:121, 135), and a form is selected by "a vendor's name" (DESIGN:262)
- `cloudflare.r2()` takes no field, so under form [09] of section 01 it prints as a bare word, and the category it serves is a fact of its vendor's module, not of the document
- One vendor can offer several categories: Hetzner's provider holds servers, volumes, load balancers, and DNS zones (`hcloud_zone`, `hcloud_zone_rrset`), and Cloudflare's holds R2, DNS, and more (section 05)
- Both S3 vendors of the root sketch appear in one backend: `backblaze.b2` as `store` and `cloudflare.zone` as a zone (SHAPE:85-97), and `hosting: 'vendor'` "resolves each category to the one vendor of this backend that offers it, and two candidates fail planning by name" (SHAPE:157); no line states which values make a vendor one "of this backend"
- `backblaze.b2(bucket)` takes a bucket where `cloudflare.r2()` takes none (SHAPE:94, 121), so the two S3 vendors take two shapes in the sketches
- Two forms for one category and two members for one category need the category of each value, which `catalog` and `providers` hold (ARCH:181), so the document alone refuses only two values of one builder
- Radius refuses two recipe packs that hold one type with HTTP 409 (`resolver` 06.3[05]), and Score takes the first match in list order (`resolver` 06.3[14])
- Radius finds a recipe for a type by the first pack in list order that holds it, and fails by name when none holds it (`pkg/recipes/configloader/environment.go:406, 453-501` at `v0.62.0`)

### [03.10]-[EMPTY_MACHINES]

Gap [43]: whether `machines` of a named environment can be empty. `machines` defaults to none (SHAPE:130), and an empty list equals one left out (form [13] of section 01). An environment with no machine places nothing self-hosted, and under `hosting: 'vendor'` a hosted part needs no machine (DESIGN:173, 275), where an app process runs on a machine or a cluster node alone (SHAPE:154, 155). `on` with no machine is refused under rule [03] of section 02.3, and no line refuses an environment of no machine and an app process. Kamal refuses a role with no host and a configuration with no server and no accessory (04.3[02]), and Radius accepts an environment of no compute and no provider (04.2[03]).

## [04]-[PEERS]

Each peer read at its newest tag on 2026-11-24, from the GitHub release API: `microsoft/aspire@v17.0.0` (2026-11-18), `radius-project/radius@v0.62.0` (2026-10-27), `basecamp/kamal@v2.12.0` (2026-06-18), and `alchemy-run/alchemy@v2.0.0-beta.87` (2026-11-12, npm `latest` of `alchemy` and of `@alchemy.run/hetzner`, `cloudflare`, `github`, `doppler`). Paths are relative to each repository, and rows of `resolver` 06 are not repeated.

### [04.1]-[ASPIRE]

| [INDEX] | [CONCERN]              | [FACT]                                                                                                                                                                         | [CITATION]                                                                                                          |
| :-----: | :--------------------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------ |
|  [01]   | Environment binding    | `WithComputeEnvironment` adds one annotation, and the last one binds                                                                                                           | `src/Aspire.Hosting/ResourceBuilderExtensions.cs:5212-5219`, `ApplicationModel/ResourceExtensions.cs:1049-1056`     |
|  [02]   | One environment        | Binds every unbound compute resource to it, and with none or several binds nothing                                                                                             | `src/Aspire.Hosting/DistributedApplication.cs:756-788`                                                              |
|  [03]   | Several, one unbound   | Refused: "Compute resource(s) '…' are not assigned to a compute environment, but the model contains multiple compute environments ('…')"                                       | `src/Aspire.Hosting/Pipelines/DistributedApplicationPipeline.cs:302-312, 336-370`                                   |
|  [04]   | Several at once        | Each environment adds its own publish step and writes its own output folder                                                                                                    | `src/Aspire.Hosting.Docker/DockerComposeEnvironmentResource.cs:79-86`, `src/Shared/PublishingContextUtils.cs:12-23` |
|  [05]   | Name rule              | 1 to 64 ASCII letters, digits, and `-`, a letter first, no `--`, no trailing `-`, mixed case allowed                                                                           | `src/Aspire.Hosting/ApplicationModel/ModelName.cs:11-15, 70-118`                                                    |
|  [06]   | Name across kinds      | Unique across every kind, compared without case, a repeat refused at add and again at build                                                                                    | `ApplicationModel/ResourceCollection.cs:15, 118-121`, `DistributedApplicationBuilder.cs:894-901`                    |
|  [07]   | Printed reference      | A template of `{name.connectionString}`, `{name.bindings.<endpoint>.<url\|host\|port\|…>}`, `{name.value}`, with `{{` and `}}` escaping                                        | `ApplicationModel/EndpointReference.cs:170-187`, `Publishing/ManifestExpression.cs:13-40`                           |
|  [08]   | Endpoint               | `Name`, `Protocol`, `Port`, `TargetPort`, `UriScheme`, `TargetHost`, `Transport`, `IsExternal`, `IsProxied`, `TlsEnabled`, and no host name or path                            | `ApplicationModel/EndpointAnnotation.cs:188-325`                                                                    |
|  [09]   | Host and path          | Stated on a routing resource of an environment: `AddIngress(name).WithPath(host, path, endpoint)`, `AddGateway(name).WithRoute(host, path, endpoint)`, YARP's `WithMatchHosts` | `src/Aspire.Hosting.Kubernetes/KubernetesIngressExtensions.cs:42-315`, `KubernetesGatewayExtensions.cs:34-197`      |
|  [10]   | Routed endpoint        | Refused at publish unless marked external: "endpoint '…' is not marked as external but is being routed by …"                                                                   | `src/Aspire.Hosting.Kubernetes/Extensions/EndpointRoutingValidation.cs:15-54`                                       |
|  [11]   | Lifetime               | Per container resource: `Session`, `Persistent`, held as `PersistenceMode` of `Session`, `Persistent`, `Resource`, `ParentProcess`; no environment-level default found         | `ContainerResourceBuilderExtensions.cs:610-620`, `ApplicationModel/PersistenceAnnotation.cs:13-34`                  |
|  [12]   | Per-environment values | Keyed by the CLI's `--environment`: deployment state in `{environment}.json`, a secrets file per environment, and a Compose `.env.{environment}`                               | `DistributedApplicationBuilder.cs:986-994, 1194-1228`, `DockerComposeEnvironmentResource.cs:597-603`                |
|  [13]   | Per-target override    | `PublishAsDockerComposeService`, `PublishAsKubernetesService`, `PublishAsAzureContainerApp`, each read by its own target alone                                                 | `src/Aspire.Hosting.Docker/DockerComposeServiceExtensions.cs:35`, `DockerComposeEnvironmentResource.cs:95`          |

### [04.2]-[RADIUS]

| [INDEX] | [CONCERN]                       | [FACT]                                                                                                                                                                                                               | [CITATION]                                                                                                    |
| :-----: | :------------------------------ | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------ |
|  [01]   | `Radius.Core` environment       | Every field optional: `recipePacks`, `recipeParameters` by type, `providers.azure`, `providers.kubernetes.namespace`, `providers.aws` of `accountId` and `region`, `terraformSettings`, `bicepSettings`, `simulated` | `typespec/Radius.Core/environments.tsp:154-214`                                                               |
|  [02]   | `Applications.Core` environment | `compute` required, of one kind `kubernetes` with `namespace`, then `providers`, `simulated`, `recipes` by type and name, `recipeConfig`, `extensions`                                                               | `typespec/Applications.Core/environments.tsp:59-191`, `typespec/radius/v1/resources.tsp:115-132`              |
|  [03]   | Empty compute                   | `Radius.Core` accepts an environment of no compute and no provider, its namespace resolving to `""`                                                                                                                  | `pkg/rp/kube/resources.go:102-109`, `pkg/recipes/configloader/environment.go:184-190`                         |
|  [04]   | `simulated`                     | Renders resources and deploys none, and runs no recipe                                                                                                                                                               | `pkg/recipes/engine/engine.go:83-87, 142-145`, `pkg/corerp/backend/deployment/deploymentprocessor.go:295-301` |
|  [05]   | Name rule                       | 63 characters at most, `^[A-Za-z]([-A-Za-z0-9]*[A-Za-z0-9])?$`                                                                                                                                                       | `typespec/radius/v1/resources.tsp:26-29`                                                                      |
|  [06]   | Printed reference               | A full resource id, `/planes/radius/local/resourceGroups/<group>/providers/Applications.Core/environments/<name>`                                                                                                    | `typespec/Applications.Core/examples/2023-10-01-preview/Applications_CreateOrUpdate.json:11`                  |
|  [07]   | Connection                      | `source` is a URL or a resource id, else refused: "invalid source: …. Must be either a URL or a valid resourceID"                                                                                                    | `pkg/corerp/renderers/container/render.go:90-97`                                                              |
|  [08]   | Gateway                         | `routes` required, `hostname` of `prefix` or `fullyQualifiedHostname`, `tls`, `internal`                                                                                                                             | `typespec/Applications.Core/gateways.tsp:51-100`                                                              |
|  [09]   | Route                           | `path`, `destination` ("The URL or id of the service to route to"), `replacePrefix`, `enableWebsockets`, `timeoutPolicy`, each optional                                                                              | `typespec/Applications.Core/gateways.tsp:103-129`                                                             |
|  [10]   | Route's port                    | The destination URL's port, 80 for `http` with none, else the dependency's computed `port`                                                                                                                           | `pkg/corerp/renderers/gateway/render.go:289-313, 499-520`                                                     |
|  [11]   | Host name                       | A stated full name, else `{prefix}.{app}.{IP}.nip.io`, else `{gateway}.{app}.{IP}.nip.io`                                                                                                                            | `pkg/corerp/renderers/gateway/render.go:423-472`                                                              |
|  [12]   | One namespace, two environments | Refused with 409 `NamespaceAlreadyInUse`, and a changed namespace with 400 `NamespaceImmutable`                                                                                                                      | `pkg/corerp/frontend/controller/environments/v20250801preview/createorupdateenvironment.go:308-326`           |

### [04.3]-[KAMAL]

| [INDEX] | [CONCERN]           | [FACT]                                                                                                                                                                                            | [CITATION]                                                                                                   |
| :-----: | :------------------ | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | :----------------------------------------------------------------------------------------------------------- |
|  [01]   | Hosts               | `servers` is a list, which becomes role `web`, or a map of roles; a host is a string, or `host: tag`, with no check of its form                                                                   | `lib/kamal/configuration/servers.rb:15-24`, `validator.rb:118-136`                                           |
|  [02]   | Empty role          | Refused: "No servers specified for the X role", lifted by `allow_empty_roles` for every role but the primary                                                                                      | `lib/kamal/configuration.rb:333-361`                                                                         |
|  [03]   | Accessory placement | Exactly one of `host`, `hosts`, `role`, `roles`, `tag`, `tags`, else refused; a host outside `servers` is allowed                                                                                 | `lib/kamal/configuration/validator/accessory.rb:5-7`, `docs/accessory.yml:3-4`                               |
|  [04]   | Accessory fields    | `service`, `image`, `registry`, `cmd`, `port` (`p` becomes `p:p`), `labels`, `options` with `restart` of `unless-stopped`, `env`, `files`, `directories`, `volumes`, `network` (`kamal`), `proxy` | `lib/kamal/configuration/accessory.rb:23-166`                                                                |
|  [05]   | Accessory name      | `<service>-<accessory>` unless stated, used as the container's name and label                                                                                                                     | `lib/kamal/configuration/accessory.rb:26-28, 145-147`                                                        |
|  [06]   | Proxy               | `host` or `hosts`, never both, unchecked in form; `app_port` 80; `ssl`; `path_prefix`; `strip_path_prefix`; `healthcheck` of `path` `/up`, `interval`, `timeout`; `response_timeout`; `buffering` | `lib/kamal/configuration/proxy.rb:20-92`, `validator/proxy.rb:6-33`                                          |
|  [07]   | Proxy per role      | The primary role runs it unless `proxy: false`, others with `proxy: true` or a map merged over the root's                                                                                         | `lib/kamal/configuration/role.rb:70-72, 167-188`                                                             |
|  [08]   | `ssh`               | `user` `root`, `port` 22, `proxy` as `host` or `user@host`, `proxy_command`, `keys`, `key_data`, `keys_only`, `config`, `forward_agent`                                                           | `lib/kamal/configuration/ssh.rb:14-75`                                                                       |
|  [09]   | Tunnelled registry  | `server: localhost:<port>` needs no credentials, runs `registry:3` on the deploying computer, and opens an SSH remote forward to each host                                                        | `lib/kamal/configuration/registry.rb:10-39`, `commands/registry.rb:24`, `cli/build/port_forwarding.rb:27-61` |
|  [10]   | Destinations        | `-d <dest>` merges `deploy.<dest>.yml` over `deploy.yml`, any key overridable, validated once after the merge; the name enters container names, labels, and secrets files                         | `lib/kamal/configuration.rb:28-59`, `role.rb:129, 213`, `secrets.rb:44`                                      |

### [04.4]-[ALCHEMY]

| [INDEX] | [CONCERN]                 | [FACT]                                                                                                                                                         | [CITATION]                                                                                  |
| :-----: | :------------------------ | :------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------ |
|  [01]   | Hetzner server            | `serverType` and `image` required, `location` default `nbg1`, `name` generated when left out, `sshKeys`, `networks`, `firewalls`, `userData` of 32 KiB at most | `packages/hetzner/src/Server.ts:32, 84-181`                                                 |
|  [02]   | Plan and location types   | Plain `string`, passed unchanged to the API, with no known list; `'a' \| (string & {})` appears for zone status and record types alone                         | `packages/hetzner/src/Server.ts:89-106, 994-999`, `Zone.ts:30-37`, `RecordSet.ts:43-60`     |
|  [03]   | GitHub repository         | `owner` and `name` required, `visibility` of `public`, `private`, `internal` defaulting to `public`, merge as three booleans each `true`                       | `packages/github/src/Repository.ts:29, 36, 54, 98-127`                                      |
|  [04]   | Cloudflare zone, R2       | Zone: `name` required, `type`; R2: `name` generated when left out, closed `storageClass`, `jurisdiction`, `locationHint`                                       | `packages/cloudflare/src/Zone/Zone.ts:21, 130-150`, `R2/Bucket.ts:188-289, 672-675`         |
|  [05]   | Cloudflare account        | `CLOUDFLARE_ACCOUNT_ID` required beside the token, a variable of Alchemy's own                                                                                 | `packages/cloudflare/src/Auth/AuthProvider.ts:481-491, 503`                                 |
|  [06]   | Doppler, Tailscale, B2    | Doppler reads secrets into a stack and creates no project; no Tailscale or Backblaze resource exists                                                           | `packages/doppler/src/index.ts:1-17`, `SecretsProvider.ts:24-28`                            |
|  [07]   | Reference                 | A prop takes a resource or its output (`zone.zoneId`), or a `{ id }` stub                                                                                      | `packages/alchemy/src/Input.ts:11-29`, `packages/hetzner/src/Server.ts:35-39`               |
|  [08]   | Identity                  | A namespace path and a logical id joined by `/`, a repeat of another type refused                                                                              | `packages/alchemy/src/FQN.ts:50-54`, `Resource.ts:475-490`                                  |
|  [09]   | Physical name             | `${stack}-${id}-${stage}-` and 16 base32 characters, cut with an 8-character hash past a limit (63, lowercase for a server and a bucket)                       | `packages/alchemy/src/PhysicalName.ts:59-91`, `hetzner/src/Server.ts:460-467`               |
|  [10]   | Stage                     | One name per run, from `--stage`, `$ALCHEMY_STAGE`, or `live_$USER`, entering physical names and labels and selecting no machine                               | `packages/alchemy/src/Cli/commands/flags.ts:26-88`, `Stage.ts:3`                            |
|  [11]   | Removal of account things | A repository and a zone default to `retain`, and a zone it did not create needs `adopt(true)`                                                                  | `packages/github/src/Repository.ts:399-400`, `packages/cloudflare/src/Zone/Zone.ts:183-236` |

- Kamal leaves a host's form unchecked (04.3[01]), and Alchemy passes a writer's server name to Hetzner unchecked (`packages/hetzner/src/Server.ts:84-88`)
- Kamal pairs a process with machines as a role, one `cmd` on its own `hosts`, and a destination file states other hosts for that role (04.3[01], [10]), the nearest peer of a `place` row; Aspire binds a whole resource to one environment, and Radius schedules on Kubernetes

## [05]-[VENDORS_SLICE]

### [05.1]-[PROVIDERS]

Each provider at its newest release on 2026-11-24, from GitHub's release API, every one resolved by OpenTofu 1.13.10 from `registry.opentofu.org` with no prerelease newer:

| [INDEX] | [VENDOR_VALUE]      | [PROVIDER]              | [RELEASE] | [DATE]     | [RESOURCE_BEHIND_IT]                | [CREDENTIAL_VARIABLES]                                                                                                                        | [ACCOUNT_SCOPE_FROM]                                                |
| :-----: | :------------------ | :---------------------- | :-------- | :--------- | :---------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------ |
|  [01]   | `hetzner.server`    | `hetznercloud/hcloud`   | `v1.70.2` | 2026-10-26 | `hcloud_server`                     | `HCLOUD_TOKEN`                                                                                                                                | The token, which belongs to one project                             |
|  [02]   | `cloudflare.zone`   | `cloudflare/cloudflare` | `v5.29.0` | 2026-11-11 | `cloudflare_zone`                   | `CLOUDFLARE_API_TOKEN`, or `CLOUDFLARE_API_KEY` with `CLOUDFLARE_EMAIL`, or `CLOUDFLARE_API_USER_SERVICE_KEY`                                 | A required `account.id` argument, no variable                       |
|  [03]   | `cloudflare.r2`     | `cloudflare/cloudflare` | `v5.29.0` | 2026-11-11 | `cloudflare_r2_bucket`              | Same                                                                                                                                          | A required `account_id` argument, no variable                       |
|  [04]   | `github.repository` | `integrations/github`   | `v6.13.0` | 2026-07-08 | `github_repository`                 | `GITHUB_TOKEN`, or `GITHUB_APP_ID`, `GITHUB_APP_INSTALLATION_ID`, `GITHUB_APP_PEM_FILE`                                                       | `GITHUB_OWNER`, else the owner of the token                         |
|  [05]   | `tailscale.tailnet` | `tailscale/tailscale`   | `v0.30.0` | 2026-11-13 | None: no resource creates a tailnet | `TAILSCALE_API_KEY`, or `TAILSCALE_OAUTH_CLIENT_ID` with `TAILSCALE_OAUTH_CLIENT_SECRET`, `TAILSCALE_AUDIENCE`, or `TAILSCALE_IDENTITY_TOKEN` | `TAILSCALE_TAILNET`, default `-`, the tailnet owning the credential |
|  [06]   | `doppler.project`   | `DopplerHQ/doppler`     | `v1.23.2` | 2026-11-17 | `doppler_project`                   | `DOPPLER_TOKEN`, or `DOPPLER_OIDC_IDENTITY` with `DOPPLER_OIDC_TOKEN`                                                                         | The token's workplace                                               |
|  [07]   | `backblaze.b2`      | `Backblaze/b2`          | `v0.14.1` | 2026-10-23 | `b2_bucket`                         | `B2_APPLICATION_KEY_ID` and `B2_APPLICATION_KEY`                                                                                              | The key's account, whose region fixes each bucket's                 |

- Variables: `hetznercloud/terraform-provider-hcloud@v1.70.2:hcloud/plugin_provider.go:145`, `cloudflare/terraform-provider-cloudflare@v5.29.0:internal/provider.go:432-456`, `integrations/terraform-provider-github@v6.13.0:github/provider.go:48, 61, 76-90`, `tailscale/terraform-provider-tailscale@v0.30.0:tailscale/provider_framework.go:54-90, 118-137`, `DopplerHQ/terraform-provider-doppler@v1.23.2:doppler/provider.go:21-50`, `Backblaze/terraform-provider-b2@v0.14.1:b2/provider.go:93-111`
- SHAPE:108 and DESIGN:1075 name one variable per credential (`HCLOUD_TOKEN`): B2 takes two variables for one credential, Tailscale and GitHub each take one of several sets, and Cloudflare's account id is a value no variable holds
- Tailscale, Doppler, and GitHub each accept a workload identity from GitHub Actions: `TAILSCALE_AUDIENCE` and `tailscale_federated_identity`, `DOPPLER_OIDC_IDENTITY` and `doppler_service_account_identity`, and a GitHub App for GitHub
- OpenTofu's newest release is `v1.13.10` of 2026-11-23, after `v1.13.9` of 2026-11-05 that ARCH:527 names

### [05.2]-[HETZNER_SERVER]

`hcloud_server`, `hetznercloud/terraform-provider-hcloud@v1.70.2:internal/server/resource.go`. Arguments a writer can set, with [ON_CHANGE] read from `ForceNew` of the schema; computed attributes are `ipv4_address`, `ipv6_address`, `ipv6_network`, `status`, `primary_disk_size`, and a deprecated `backup_window`:

| [INDEX] | [ARGUMENT]                                   | [TYPE]           | [STANDING]                 | [DEFAULT]        | [ON_CHANGE] | [CLOSED_SET]                            | [SPECS_INTEGRATE]                       | [LINES]           |
| :-----: | :------------------------------------------- | :--------------- | :------------------------- | :--------------- | :---------- | :-------------------------------------- | :-------------------------------------- | :---------------- |
|  [01]   | `name`                                       | Text             | Required                   | None             | In place    | None                                    | The machine's name                      | 46-49             |
|  [02]   | `server_type`                                | Text             | Required                   | None             | In place    | None: looked up through the API         | `size`                                  | 50-53             |
|  [03]   | `location`                                   | Text             | Optional, computed         | Hetzner's        | Replace     | None                                    | `region`                                | 67-72             |
|  [04]   | `image`                                      | Text, not empty  | Optional, computed         | None             | Replace     | None: looked up per server architecture | Unstated: the baseline names no image   | 54-66, 321-329    |
|  [05]   | `datacenter`                                 | Text             | Deprecated, refused if set | None             | None        | None                                    | No                                      | 73-85             |
|  [06]   | `user_data`                                  | Text             | Optional                   | None             | Replace     | None                                    | Cloud-init that installs the access key | 87-100            |
|  [07]   | `ssh_keys`                                   | List of text     | Optional                   | None             | Replace     | None                                    | The access key, if not by `user_data`   | 101-114           |
|  [08]   | `keep_disk`                                  | Boolean          | Optional                   | `false`          | In place    | None                                    | No                                      | 115-119           |
|  [09]   | `backups`                                    | Boolean          | Optional                   | `false`          | In place    | None                                    | No                                      | 130-134           |
|  [10]   | `iso`, `rescue`                              | Text             | Optional                   | None             | In place    | None                                    | No                                      | 151-158           |
|  [11]   | `labels`                                     | Map of text      | Optional                   | None             | In place    | Hetzner's label rule                    | No                                      | 159-166           |
|  [12]   | `public_net`                                 | Blocks           | Optional                   | IPv4 and IPv6 on | In place    | None                                    | No                                      | 178-192           |
|  [13]   | `network`                                    | Blocks           | Optional                   | None             | In place    | None                                    | No: the private network is Tailscale's  | Schema, 1476-1495 |
|  [14]   | `firewall_ids`, `ignore_remote_firewall_ids` | Numbers, boolean | Optional                   | `false`          | In place    | None                                    | No                                      | 242-259           |
|  [15]   | `placement_group_id`                         | Number           | Optional                   | None             | In place    | None                                    | No                                      | 260-263           |
|  [16]   | `delete_protection`, `rebuild_protection`    | Boolean          | Optional                   | `false`          | In place    | None                                    | No                                      | 264-273           |
|  [17]   | `shutdown_before_deletion`                   | Boolean          | Optional                   | `false`          | In place    | None                                    | No                                      | 274-278           |
|  [18]   | `allow_deprecated_images`                    | Boolean          | Deprecated, unused         | None             | None        | None                                    | No                                      | 120-124           |
|  [19]   | `timeouts.create`                            | Text             | Optional                   | None             | None        | None                                    | No                                      | Schema            |

- `hcloud_ssh_key` takes `name` and `public_key`, both required, and `labels`
- The provider holds no list of plans or locations: data sources `hcloud_server_types` and `hcloud_locations` read them live through the API
- The provider holds `hcloud_zone`, `hcloud_zone_record`, `hcloud_zone_rrset`, `hcloud_storage_box`, `hcloud_volume`, and `hcloud_load_balancer`, so Hetzner offers DNS and storage beside machines
- The specs name `size` and `region` (SHAPE:85), where the provider and Hetzner's API name `server_type` and `location`

### [05.3]-[CLOUDFLARE_ZONE_AND_RECORD]

`cloudflare_zone`, `cloudflare/terraform-provider-cloudflare@v5.29.0:internal/services/zone/schema.go`:

| [INDEX] | [ARGUMENT]            | [TYPE]       | [STANDING]         | [ON_CHANGE] | [CLOSED_SET]                                                       | [SPECS_INTEGRATE] | [LINES] |
| :-----: | :-------------------- | :----------- | :----------------- | :---------- | :----------------------------------------------------------------- | :---------------- | :------ |
|  [01]   | `name`                | Text         | Required           | Replace     | None: up to 253 characters, labels of 63 at most (its description) | The domain        | 77-81   |
|  [02]   | `account.id`          | Text         | `account` required | Replace     | None                                                               | Not drawn         | 82-91   |
|  [03]   | `type`                | Text         | Optional, computed | In place    | `full`, `partial`, `secondary`, `internal`                         | No                | 98-111  |
|  [04]   | `paused`              | Boolean      | Optional, computed | In place    | None                                                               | No                | 92-97   |
|  [05]   | `vanity_name_servers` | List of text | Optional, computed | In place    | Business and Enterprise plans alone                                | No                | 112-119 |

- Computed: `name_servers`, which a person sets at the registrar, `status` of `initializing`, `pending`, `active`, `moved` (lines 152-163), `verification_key`, `activated_on`, and `meta`
- `cloudflare_dns_record`, one per route (DESIGN:325), takes `zone_id`, `name` ("or @ for the zone apex"), `type`, and `ttl` as required, `type` from `A`, `AAAA`, `CNAME`, and 18 more, and `ttl` of 1 for automatic or 60 to 86400, with `content`, `proxied`, `comment`, `tags`, and `settings` optional
- Data source `cloudflare_accounts` lists the accounts a token reaches, with `name` as a filter

### [05.4]-[CLOUDFLARE_R2]

`cloudflare_r2_bucket`, `cloudflare/terraform-provider-cloudflare@v5.29.0:internal/services/r2_bucket/schema.go`:

| [INDEX] | [ARGUMENT]      | [TYPE] | [STANDING]         | [ON_CHANGE]                                        | [CLOSED_SET]                                 | [SPECS_INTEGRATE]                       | [LINES] |
| :-----: | :-------------- | :----- | :----------------- | :------------------------------------------------- | :------------------------------------------- | :-------------------------------------- | :------ |
|  [01]   | `name`          | Text   | Required           | Replace                                            | None                                         | A bucket per share, derivation unstated | 64-68   |
|  [02]   | `account_id`    | Text   | Required           | Replace                                            | None                                         | Not drawn                               | 69-73   |
|  [03]   | `location`      | Text   | Optional, computed | Replace if stated; honored at first creation alone | `apac`, `eeur`, `enam`, `weur`, `wnam`, `oc` | No                                      | 74-92   |
|  [04]   | `jurisdiction`  | Text   | Optional, computed | Replace                                            | `default`, `eu`, `fedramp`, `us`             | No                                      | 93-107  |
|  [05]   | `storage_class` | Text   | Optional, computed | In place                                           | `Standard`, `InfrequentAccess`               | No                                      | 108-116 |

- Beside it the provider holds `cloudflare_r2_bucket_cors`, `_lifecycle`, `_lock`, `_event_notification`, `_sippy`, `cloudflare_r2_custom_domain`, `cloudflare_r2_managed_domain`, and `cloudflare_r2_data_catalog`
- An S3 client of R2 takes an Access Key ID that is an API token's `id` and a Secret Access Key that is the SHA-256 hash of the token's `value` (<https://developers.cloudflare.com/r2/api/tokens/index.md>, lines 146-147), so a bucket's S3 credential is a `cloudflare_api_token` or `cloudflare_account_token` resource, not an argument of the bucket

### [05.5]-[GITHUB_REPOSITORY]

`github_repository`, `integrations/terraform-provider-github@v6.13.0:github/resource_github_repository.go`. Every argument; computed attributes are `full_name`, `html_url`, `ssh_clone_url`, `http_clone_url`, `git_clone_url`, `svn_url`, `node_id`, `repo_id`, and `primary_language`:

| [INDEX] | [ARGUMENT]                                                                                | [STANDING]                              | [DEFAULT]                                | [CLOSED_SET]                                                    | [SPECS_INTEGRATE]      | [LINES]                  |
| :-----: | :---------------------------------------------------------------------------------------- | :-------------------------------------- | :--------------------------------------- | :-------------------------------------------------------------- | :--------------------- | :----------------------- |
|  [01]   | `name`                                                                                    | Required                                | None                                     | Matches `^[-a-zA-Z0-9_.]{1,100}$`                               | Not drawn              | 39-42                    |
|  [02]   | `visibility`                                                                              | Optional, computed                      | None                                     | `public`, `private`, `internal`                                 | `visibility: 'public'` | 62-66                    |
|  [03]   | `private`                                                                                 | Deprecated, conflicts with `visibility` | None                                     | None                                                            | No                     | 55-60                    |
|  [04]   | `allow_merge_commit`, `allow_squash_merge`, `allow_rebase_merge`                          | Optional                                | `true` each                              | None                                                            | `merge: 'squash'`      | 227-243                  |
|  [05]   | `allow_auto_merge`, `allow_update_branch`, `delete_branch_on_merge`                       | Optional                                | `false`                                  | None                                                            | No                     | 245-250, 281-286, Schema |
|  [06]   | `squash_merge_commit_title`                                                               | Optional                                | `COMMIT_OR_PR_TITLE`                     | `PR_TITLE`, `COMMIT_OR_PR_TITLE`, in its description alone      | No                     | 257-262                  |
|  [07]   | `squash_merge_commit_message`                                                             | Optional                                | `COMMIT_MESSAGES`                        | `PR_BODY`, `COMMIT_MESSAGES`, `BLANK`, in its description alone | No                     | 263-268                  |
|  [08]   | `merge_commit_title`                                                                      | Optional                                | `MERGE_MESSAGE`                          | `PR_TITLE`, `MERGE_MESSAGE`, in its description alone           | No                     | 269-274                  |
|  [09]   | `merge_commit_message`                                                                    | Optional                                | `PR_TITLE`                               | `PR_BODY`, `PR_TITLE`, `BLANK`, in its description alone        | No                     | 275-280                  |
|  [10]   | `web_commit_signoff_required`, `allow_forking`                                            | Optional, computed                      | None                                     | None                                                            | No                     | 251-256, 287-292         |
|  [11]   | `auto_init`, `default_branch` (deprecated), `archived`, `archive_on_destroy`              | Optional                                | `archived` `false`                       | None                                                            | No                     | 293-325                  |
|  [12]   | `description`, `homepage_url`, `gitignore_template`, `license_template`, `is_template`    | Optional                                | None                                     | None                                                            | No                     | Schema                   |
|  [13]   | `has_issues`, `has_discussions`, `has_projects`, `has_wiki`, `has_downloads` (deprecated) | Optional                                | None                                     | None                                                            | No                     | Schema                   |
|  [14]   | `topics`                                                                                  | Optional, computed                      | None                                     | Each matches `^[a-z0-9][a-z0-9-]{0,49}$`                        | No                     | 390-397                  |
|  [15]   | `vulnerability_alerts`, `ignore_vulnerability_alerts_during_read`                         | Deprecated                              | None                                     | None                                                            | No                     | Schema                   |
|  [16]   | `fork`, `source_owner`, `source_repo`                                                     | Optional, computed, replace on change   | None                                     | None                                                            | No                     | 499-501                  |
|  [17]   | `pages` block                                                                             | Optional, one                           | `build_type` `legacy`, `source.path` `/` | `build_type`: `legacy`, `workflow`                              | No                     | 340-360                  |
|  [18]   | `security_and_analysis` block                                                             | Optional, one                           | None                                     | Six `status` fields of `enabled`, `disabled`                    | No                     | 100-190                  |
|  [19]   | `template` block                                                                          | Optional, one                           | `include_all_branches` `false`           | `owner` and `repository` required inside                        | No                     | Schema                   |

- No single argument holds a merge method: `merge: 'squash'` of SHAPE:90 maps to three booleans, and the provider's defaults allow all three
- The consuming repository holds the definition and exists before a first apply (DESIGN:1081), so its `github_repository` is imported or created; no line states which
- Beside it the provider holds `github_repository_ruleset`, `github_branch_protection`, `github_actions_secret`, `github_actions_variable`, `github_repository_environment`, and `github_actions_repository_permissions`, which "repository settings, and CI identity" of DESIGN:1082 can reach

### [05.6]-[TAILSCALE]

No resource of `tailscale/tailscale` `v0.30.0` creates a tailnet: its 20 resources act inside the tailnet its credential owns, chosen by the provider's `tailnet` (`tailscale/terraform-provider-tailscale@v0.30.0:tailscale/provider_framework.go:86, 119`). Those that bear on `network: tailscale.tailnet()`:

| [INDEX] | [RESOURCE]                     | [ARGUMENTS]                                                                                                                                                                                                                                                                                                                                | [BEARS_ON]                                           |
| :-----: | :----------------------------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :--------------------------------------------------- |
|  [01]   | `tailscale_tailnet_key`        | `ephemeral`, `reusable`, `preauthorized` (each `false`), `expiry` (7776000 seconds), `tags`, `description`, `recreate_if_invalid` of `always`, `never`; computed `key`                                                                                                                                                                     | A machine joining, from the baseline (DESIGN:512)    |
|  [02]   | `tailscale_tailnet_settings`   | `devices_approval_on`, `devices_auto_updates_on`, `devices_key_duration_days`, `https_enabled`, `users_approval_on`, `acls_externally_managed_on`, `acls_external_link`, `network_flow_logging_on`, `posture_identity_collection_on`, `route_selection` (four words), `users_role_allowed_to_join_external_tailnet` of none, member, admin | Settings of the tailnet, none drawn                  |
|  [03]   | `tailscale_acl`                | `acl` required, as JSON or HuJSON, `overwrite_existing_content`, `reset_acl_on_destroy`                                                                                                                                                                                                                                                    | Who reaches which machine, none drawn                |
|  [04]   | `tailscale_federated_identity` | `issuer`, `subject`, `scopes` required, `audience`, `custom_claim_rules`, `tags`                                                                                                                                                                                                                                                           | CI reaching machines with no stored key (trial [07]) |
|  [05]   | `tailscale_oauth_client`       | `scopes` required, `tags`, `description`                                                                                                                                                                                                                                                                                                   | A stored credential for CI                           |

- `route_selection` and the external-tailnet role are closed by `stringvalidator.OneOf` over constants of the Tailscale client (`resource_tailnet_settings.go:125-134, 176-186`)
- The tailnet key's defaults come from `resource_tailnet_key.go:79-133`

### [05.7]-[DOPPLER]

`doppler_project` takes `name`, required, and `description`, optional (`DopplerHQ/terraform-provider-doppler@v1.23.2:doppler/resource_project.go:20-29`). A secret sits in a config of an environment of a project:

| [INDEX] | [RESOURCE]                                       | [REQUIRED]                                  | [OPTIONAL]                                              | [CLOSED_SET]                                                                  |
| :-----: | :----------------------------------------------- | :------------------------------------------ | :------------------------------------------------------ | :---------------------------------------------------------------------------- |
|  [01]   | `doppler_environment`                            | `project`, `name`, `slug`                   | `personal_configs`                                      | None                                                                          |
|  [02]   | `doppler_config`                                 | `project`, `environment`, `name`            | `inheritable`, `inherits`                               | None                                                                          |
|  [03]   | `doppler_secret`                                 | `project`, `config`, `name`, `value`        | `visibility` (`masked`), `value_type` (`string`)        | `visibility`: `masked`, `unmasked`, `restricted` (`resource_secret.go:53-54`) |
|  [04]   | `doppler_service_token`                          | `project`, `config`, `name`, each replacing | `access` (`read`)                                       | `access`: `read`, `read/write` (`resource_service_token.go:41-43`)            |
|  [05]   | `doppler_service_account`, `_token`, `_identity` | `name`, then `service_account_slug`         | `workplace_role`, `workplace_permissions`, `expires_at` | None                                                                          |

- DESIGN:1082 states that the bootstrap unit "creates secret-store configs", and no line names the environment or config that holds credentials, the root key, or machine keys

### [05.8]-[BACKBLAZE_B2]

`b2_bucket`, `Backblaze/terraform-provider-b2@v0.14.1:b2/resource_b2_bucket.go`:

| [INDEX] | [ARGUMENT]                       | [STANDING]                     | [CLOSED_SET]                                                                       | [SPECS_INTEGRATE] | [LINES] |
| :-----: | :------------------------------- | :----------------------------- | :--------------------------------------------------------------------------------- | :---------------- | :------ |
|  [01]   | `bucket_name`                    | Required, not empty, replace   | None in the provider                                                               | The bucket        | 43-48   |
|  [02]   | `bucket_type`                    | Required, not empty            | None in the provider; its description names `allPublic` and `allPrivate`           | Not drawn         | 50-54   |
|  [03]   | `bucket_info`                    | Optional map                   | Keys lowercased, 50 bytes at most                                                  | No                | Schema  |
|  [04]   | `cors_rules`                     | Optional blocks                | None                                                                               | No                | Schema  |
|  [05]   | `default_server_side_encryption` | Optional, one                  | `mode` `SSE-B2`, `algorithm` `AES256`, in descriptions                             | No                | Schema  |
|  [06]   | `file_lock_configuration`        | Optional, replace when enabled | `default_retention.mode`: compliance, governance, none; `period.unit`: days, years | No                | Schema  |
|  [07]   | `lifecycle_rules`                | Optional blocks                | `file_name_prefix` required in each                                                | No                | Schema  |

- `b2_application_key` takes `key_name` and `capabilities`, required, with `bucket_ids`, `name_prefix`, and `valid_duration_in_seconds`, each replacing on change
- No argument states a region: data source `b2_account_info` returns `s3_api_url` for the key's account
- `account.store` is a bucket "which that person creates, since no unit can create the store its own record sits in" (DESIGN:1078), and `backup` takes the same builder (SHAPE:123): no line states whether a unit creates a `backup` bucket

### [05.9]-[KNOWN_NAME_OR_ANY_STRING]

What rule [03] of `SHAPE.md` section 02, "a known name that completes, or any string its vendor accepts" (SHAPE:49), meets in each layer:

| [INDEX] | [LAYER]     | [FACT]                                                                                                                                                                                                                                 | [SOURCE]                                               |
| :-----: | :---------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :----------------------------------------------------- |
|  [01]   | Provider    | `server_type`, `location`, and a zone's `name` are open text; only words a provider closes are closed (`visibility`, R2 `location`, zone `type`)                                                                                       | Sections 05.2 to 05.5                                  |
|  [02]   | Planning    | "a name its vendor rejects is refused at planning by that vendor's own answer", and "a plan or a region a vendor adds needs no release"                                                                                                | SHAPE:58                                               |
|  [03]   | Resolver    | Reads no network (ARCH:80, STANDARD:41), so a known list is data of the release, and Hetzner's live list sits behind `hcloud_server_types` and `hcloud_locations`                                                                      | Section 05.2                                           |
|  [04]   | Description | A JSON Schema of known words and open text is a union, which the generator reads as `Shape::Union` of `Word` and `Text`                                                                                                                | `crates/codegen/src/description.rs:186-199`            |
|  [05]   | TypeScript  | The generator prints a union as `'a' \| string` (`typescript/builders.rs:52-63`), which TypeScript widens to `string` with no completion, and issue #29729 "Literal String Union Autocomplete" was closed as not planned on 2024-02-24 | <https://github.com/microsoft/TypeScript/issues/29729> |
|  [06]   | Document    | Holds the text as written, as `Setting::Plain` holds any text (`tests/src/apps.rs:738-743`)                                                                                                                                            | Form [11] of section 01                                |

- The completion idiom `'a' | (string & {})` keeps literal completion beside open text in TypeScript (Unverified for TypeScript 7.1, section 08)
- Python and C# builders follow from the same description (SHAPE:596), and no form of an open union is drawn for either

### [05.10]-[WHERE_OPTION_TYPES_SIT]

| [INDEX] | [LINE_OR_CODE]                                                                                                                                    | [SOURCE]                                               |
| :-----: | :------------------------------------------------------------------------------------------------------------------------------------------------ | :----------------------------------------------------- |
|  [01]   | "each member, base, and vendor owns its option types in `catalog` and `providers`"                                                                | ARCH:181                                               |
|  [02]   | `providers` holds "one file per vendor: typed vendor values to provider resources", with that provider's version and lock hashes                  | ARCH:367, 397, 148                                     |
|  [03]   | A shape a consumer states is one type in `types`, `catalog`, or `providers`, and no second type restates it                                       | STANDARD:37                                            |
|  [04]   | `providers` and `catalog` use `types`, and `types` uses neither                                                                                   | ARCH:439-442                                           |
|  [05]   | "`codegen` reads the interface description alone, and `xtask` derives it: `xtask` uses `codegen`, `types`, and each crate that owns option types" | ARCH:464                                               |
|  [06]   | `xtask` derives the description as `schemars::schema_for!(Document)` and depends on `zirbana-types` and `zirbana-codegen` alone                   | `xtask/src/lib.rs:58`, `xtask/Cargo.toml`              |
|  [07]   | `crates/providers/src/lib.rs` holds one module per vendor: `backblaze`, `cloudflare`, `doppler`, `github`, `hetzner`                              | `crates/providers/src/lib.rs:1-10`                     |
|  [08]   | The description states per builder "the module that holds it (`zirbana/hetzner`)"                                                                 | ARCH:196                                               |
|  [09]   | The generator writes each module to `src/generated/<module>.ts` with each builder as `export function <name>`                                     | `crates/codegen/src/typescript/builders.rs:16-31, 145` |
|  [10]   | The TypeScript package exports `.` alone, the module `zirbana`                                                                                    | `packages/javascript/zirbana/package.json`             |
|  [11]   | A one-key record is a tagged form only where its key equals the builder's name                                                                    | `crates/codegen/src/description.rs:276-285`            |

- `Document` sits in `types`, and an account, a machine's capacity, `forms`, `backup`, and `zones` hold vendor values: a field of `types` naming a `providers` type is a cycle against row [04]
- Shapes peers give a set of options owned apart from the root that holds them (`resolver` 06.4): Biome keeps rule options in their own crate and has xtask generate the configuration type and schema from a registry, Vector registers configs from many modules under one trait through `typetag` and `inventory`, and OpenDAL keeps a config per service in a registry keyed by scheme
- `import { hetzner } from 'zirbana/hetzner'` and `hetzner.server(...)` (SHAPE:81, 85) call a property of an exported object, and the generator exports a function per builder from one module path, so `hetzner.server` has no generated form today, and `zirbana/hetzner` is no export of the package
- SHAPE:582 tags a machine's capacity `"hetzner"`, and under row [11] the tag is the builder's name: `server` where the builder is `hetzner.server`, `zone` and `r2` for Cloudflare's two, `tailnet`, `project`, `b2`, `repository`
- C# draws `Hetzner.Server(size: …, region: …)` (SHAPE:571) and Python `hetzner.server(size=…, region=…)` (SHAPE:564), each a member of a vendor name

## [06]-[ORDER]

What each slice needs from the other, from STANDARD:163 ("The app slice and the vendors slice then run beside each other, and the environment slice lands last, since it refers to all of them") and the fields above:

| [INDEX] | [NEED]                                                                                                  | [OF]        | [FROM]      | [SOURCE]                          |
| :-----: | :------------------------------------------------------------------------------------------------------ | :---------- | :---------- | :-------------------------------- |
|  [01]   | A type for a machine's capacity, a zone, a form value, a store, a secret store, a network, a repository | Environment | Vendors     | Sections 02.1 to 02.3             |
|  [02]   | A field that holds each vendor value, since a type enters with the consumer that reads it               | Vendors     | Environment | STANDARD:36, document.rs:28-43    |
|  [03]   | The crate the vendor types sit in, and how `Document` names them across row [04] of section 05.10       | Both        | A decision  | ARCH:181, 439-442, 464            |
|  [04]   | The tag a vendor value prints, the builder's name or the vendor's                                       | Both        | A decision  | SHAPE:582, description.rs:276-285 |
|  [05]   | A generated form for `<vendor>.<builder>` and a module per vendor                                       | Vendors     | Codegen     | Section 05.10 rows [08] to [10]   |
|  [06]   | `ssh`, which is no vendor value and has no vendor module                                                | Environment | Neither     | SHAPE:103, 244                    |
|  [07]   | Terraform JSON from a vendor value, which no phase before 07 writes                                     | Neither     | Phase 07    | STANDARD:83, ARCH:556             |

- Every field of the environment slice that holds no vendor value can be shaped without the vendors slice: machine names with `ssh`, `on`, `hosting`, `scheduling`, `servers`, `members` words, `instances`, `apps`, `place`, `settings`, `containers`, and `daemons`
- Fields that hold a vendor value: `account` whole, a machine's vendor capacity, `forms`, `backup`, and `zones`, which a `route` refers to
- The vendors slice in phase [03] holds shapes and decode alone: `providers` maps values to provider resources in phase 07 (ARCH:556), whose ledger row is "Terraform JSON, None found: `serde` records of what `providers` writes" (STANDARD:83)

## [07]-[CONTRADICTIONS]

Each row quotes both sides, with a reading where one reads both without conflict.

| [INDEX] | [SUBJECT]                        | [ONE_SIDE]                                                                                               | [OTHER_SIDE]                                                                                                                                                                                               | [READINGS]                                                                                                         |
| :-----: | :------------------------------- | :------------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------- |
|  [01]   | Tag of a vendor value            | SHAPE:582: `"form": { "hetzner": { "size": "<plan>", "region": "<region>" } }`                           | DESIGN:1258: tagged "by its builder's name", and `description.rs:276-285` takes a tag equal to the builder's name                                                                                          | The builder of `hetzner.server` is named `hetzner`, or the document prints `server`                                |
|  [02]   | Word `form`                      | SHAPE:582 names a machine's capacity `form`                                                              | SHAPE:197: "a machine's second argument is its capacity", and SHAPE:135 `forms` names a part's hosted form                                                                                                 | `form` names two concepts, against rule [04] (SHAPE:50)                                                            |
|  [03]   | Where machines sit               | SHAPE:582, 585: machines at the root, and an environment's `machines` as references                      | SHAPE:88-98: `backend` takes no `machines`, and a builder prints a referred value as its id alone (section 01 [05])                                                                                        | The kernel collects referred values into the root, or the backend states machines, or environments hold them whole |
|  [04]   | Name of a repository             | SHAPE:90: `github.repository({ visibility: 'public', merge: 'squash' })`                                 | `github_repository` requires `name` (section 05.5)                                                                                                                                                         | The name derives from the consuming repository, or the builder takes it                                            |
|  [05]   | Cloudflare's account             | SHAPE:86: `cloudflare.zone('<domain>')`, and SHAPE:108: a credential under its provider's variable alone | `cloudflare_zone` requires `account.id` and `cloudflare_r2_bucket` `account_id`, which no provider variable holds (sections 05.3, 05.4), and Alchemy reads a `CLOUDFLARE_ACCOUNT_ID` of its own (04.4[05]) | The account id derives from the token through `cloudflare_accounts`, or a value or a store entry states it         |
|  [06]   | What `tailscale.tailnet()` names | SHAPE:106: "names the private network machines join"                                                     | No resource creates a tailnet, and the tailnet is the one owning the credential by default (section 05.6)                                                                                                  | The value names the credential's tailnet, with nothing to create                                                   |
|  [07]   | One variable per credential      | SHAPE:108, DESIGN:1075: "under its provider's own variable name (`HCLOUD_TOKEN`)"                        | B2 reads `B2_APPLICATION_KEY_ID` and `B2_APPLICATION_KEY`, and Tailscale and GitHub one of several sets (section 05.1)                                                                                     | "Variable name" reads as the names a provider reads, one or more                                                   |
|  [08]   | OpenTofu                         | ARCH:527: `1.13.9`, "Stable, and 1.14 has no tag"                                                        | `v1.13.10` released 2026-11-23                                                                                                                                                                             | Newest only moves the row (BRIEF:191-200)                                                                          |
|  [09]   | Words of a machine value         | SHAPE:85: `size` and `region`                                                                            | Hetzner's provider and API: `server_type` and `location`                                                                                                                                                   | The product's words map to the vendor's in `providers`                                                             |

## [08]-[UNVERIFIED]

- Unverified: whether `'a' | (string & {})` keeps literal completion in TypeScript 7.1's language service, settled by one completion request against `typescript/sync` on a generated module
- Unverified: whether a C# method group passes to a generated builder parameter of type `Delegate`, settled by compiling one file-based program on .NET 11
- Unverified: Hetzner's rule for a server name, settled by `POST /servers` with a name of 63 characters and one with an underscore
- Unverified: B2 and R2 bucket name rules beside S3's, settled by <https://www.backblaze.com/docs/cloud-storage-buckets> and <https://developers.cloudflare.com/r2/buckets/>
- Unverified: whether a new Doppler project receives default environments and configs, settled by one `doppler_project` apply and `doppler environments` on it
- Unverified: whether Backblaze B2's S3 API honors `If-None-Match`, copied from `research/builder-review.md`, where a search for this file returned no source
- Unverified: whether Kamal's destination merge replaces or joins lists, settled by `Hash#deep_merge` of the ActiveSupport release Kamal `v2.12.0` pins
- Unverified: whether Aspire holds a lifetime default per environment or in configuration, settled by every reader of `PersistenceAnnotation` under `src/Aspire.Hosting/Dcp` at `v17.0.0`
- Unverified: whether a Radius gateway route with no `destination` or `path` is refused, settled by the gateway renderer's path for an empty destination at `v0.62.0`
- Unverified: the four `route_selection` words of the Tailscale client, settled by `tailscale/tailscale-client-go-v2` at the version `go.mod` of `v0.30.0` names
