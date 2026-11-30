# [DOCUMENT]

Every definition prints one JSON document, and the engine decodes it with the Rust types that describe it, checks it, and resolves it.

## [01]-[ENCODING]

Rules every value of a document follows:
- Documents hold what their writer stated and no default, each builder printing the fields its writer passed alone
- Fields left out decode to their type's own default where that default needs no context
- Resolver applies each default that depends on what a thing is and where it runs, which a document alone does not say
- `schema` holds the release that printed the document, filled by the kernel from its package's version
- `schema` is the root's first key in every printed document, so a document of another release is refused at `schema` before any other key is read
- Engine refuses a `schema` of any release but its own, since it arrives inside the declaring package at one version
- Every record and every variant refuses an unknown key, and a refused field keeps its exact path from the document's root
- Values with variants are tagged by their builder's word: the word alone where it takes no field (`"cache"`), else one key holding its fields
- Tagged values holding a second key beside their tag are refused
- Tags of a vendor builder are its module, a dot, and its builder: one key (`{ "digitalocean.server": {...} }`), or that text where it holds no field
- Vultr, Linode, and AWS each name their machine `instance`, and one key holding the module's name keeps them apart, each refused field at its path
- Every machine vendor module names its machine builder `server`
- Each slot taking a vendor's or a member's value is a plain closed enum of its forms in crate `document`
- Option types of each form stay in that vendor's or member's module of `document`
- Only a closed enum keeps a refused field's path and lets the description reader refuse a second variant of one tag
- `network`, each value of `forms`, and each machine's capacity decode as serde's derived externally tagged enums, which keep the variant's key
- Forms refused in a slot are refused at their own path, one segment past the slot (`capacity.ssh`)
- Relative paths of `file(...)` read from the folder of the definition file that states them, so a definition reads one file from any working folder

Sources, requests, and settings are tagged values under the same rule:

| [INDEX] | [VALUE] | [WORDS]                    | [KEYS]                                               |
| :-----: | :------ | :------------------------- | :--------------------------------------------------- |
|  [01]   | Source  | None                       | `node`, `python`, `dotnet`, `rust`, `files`, `image` |
|  [02]   | Request | `cache`, `kv`, `sqlite`    | `postgres`, `clickhouse`, `bucket`, `stream`         |
|  [03]   | Request | `queue`                    | `queue`, `receive`, `identity`, `authorization`      |
|  [04]   | Request | `devices`, `audit`, `mqtt` | `mail`, `webhooks`, `push`, `webhook`, `keys`        |
|  [05]   | Request | None                       | `inference`, `flags`, `<vendor>.events`              |
|  [06]   | Setting | `secret`                   | `setting`, holding its default as text               |

- Requests whose builder takes options or a list (`postgres`, `stream`, `identity`, `inference`) are one key holding their fields
- Documents that write the word of such a request alone are refused
- `bucket` and `queue` take an optional name and options, printing a private request's fields under their key and a named one's name beside them
- Process references decode as `{ app, process }`, an app identity and a process name, the one request with no tag
- Generators join a word and a record in one builder only where the record holds one positional argument and options
- Word `queue` is a private queue at its default retention, and `retention` of a `stream` request is 7 days where unstated
- `build`, `cache`, and `env` belong to bases `node`, `python`, `dotnet`, and `rust` alone, since `files` and `image` run no build of their own

Times, sizes, and lists:
- Times are text jiff reads, their friendly form (`'2d'`, `'1h 30m'`) or ISO 8601 (`'PT30S'`), above zero, each day counted as 24 hours
- Times refuse a month or a year, whose length no count of days fixes, and a time in whole days refuses any other length
- Times hold whole microseconds, and a part of a microsecond is refused, since PostgreSQL's `interval` and systemd's times hold none
- Sizes are text bytesize reads, a count of bytes or a number with an SI (`'50 MB'`) or IEC (`'8GiB'`) unit, above zero
- One crate owns each grammar, and no field has a meaning for zero
- Empty lists equal lists left out where both mean none
- Lists whose absence means a default other than none hold at least one item, and an empty one is refused at its path
- `apps` of an environment and `serves` of an instance are such lists, and a set row of no value overrides nothing

## [02]-[NAMES]

Each text a document holds meets one rule, refused at decode as `Value` with the rule's words:

| [INDEX] | [RULE]    | [TEXT]                                                                                              |
| :-----: | :-------- | :-------------------------------------------------------------------------------------------------- |
|  [01]   | Name      | Lowercase letter, then lowercase letters, digits, and inner hyphens, no `--`, 63 characters at most |
|  [02]   | Domain    | Labels joined by `.`, each a lowercase letter or digit, then a name's characters, 63 each, 253 all  |
|  [03]   | Host      | IP address, or a domain whose last label is no number                                               |
|  [04]   | Key       | ASCII letter, then ASCII letters and digits, no name any language's app file reserves               |
|  [05]   | Identity  | `<kind>:` and a name, other than a name its kind reserves                                           |
|  [06]   | Zone      | `zone:` and a domain                                                                                |
|  [07]   | Path      | `/`, then no whitespace and no control character                                                    |
|  [08]   | Image     | Optional registry host, a repository of lowercase components, optional `:<tag>` and `@<digest>`     |
|  [09]   | Reference | Image, holding `@sha256:` and 64 lowercase hexadecimal digits                                       |
|  [10]   | Program   | Name with no `/`, or a path from `/`                                                                |
|  [11]   | Folder    | Relative path of UTF-8 text inside its app's folder with no `..` component and no NUL               |
|  [12]   | Redirect  | Absolute URI, whose `http` form names `localhost` or a loopback address                             |
|  [13]   | Window    | One weekday or more of `mon` to `sun`, and unequal whole UTC hours `start` and `end` from 0 to 23   |

- Names a writer chooses become a route's host name, a unit name, and a label, and the name rule is the one each of those accepts
- Let's Encrypt's Boulder refuses a label with `--` at positions 3 and 4 that is no valid punycode, so a name holds no `--` anywhere
- Names refused at a later growth step would force a rename that orphans their data
- Domains keep `--` inside a label for an internationalized domain and let a label open with a digit, so a zone takes a rule of its own
- Keys of `needs` or `settings` become variable names and the field names of each language's app file
- Keys of `processes` are names, since a process becomes a container name
- Container's `image` meets the image rule and an app's `image(reference)` the reference rule, each read by `oci-spec`'s grammar
- Each text reaching a command line, a process's arguments or variables, or a path refuses a NUL at decode, since no process argument holds one

## [03]-[IDENTITIES]

Identities are `<kind>:<name>` for each thing a writer names, and an identity's kind is part of its type, so a daemon's identity never stands for a container's:

| [INDEX] | [KIND]      | [IDENTITY]           | [UNIQUE_IN]                              |
| :-----: | :---------- | :------------------- | :--------------------------------------- |
|  [01]   | App         | `app:<name>`         | Backend                                  |
|  [02]   | Machine     | `machine:<name>`     | Backend                                  |
|  [03]   | Environment | `environment:<name>` | Backend                                  |
|  [04]   | Instance    | `instance:<name>`    | Its environment                          |
|  [05]   | Container   | `container:<name>`   | Its environment, `local` counting as one |
|  [06]   | Daemon      | `daemon:<name>`      | Its environment, `local` counting as one |
|  [07]   | Zone        | `zone:<domain>`      | Its domain                               |

- Machines sit in one environment each, and separate environments can each hold `container:<name>`, since a daemon's label holds its environment
- Environments own instances, and an instance's part is no part of its identity
- Rules that read one value refuse at decode, where its path is kept
- Environment name `local` is refused at decode at `environments[<i>].id`, by an identity rule that leaves out this computer's name
- Daemons of such an environment would take the labels that daemons of `local` hold
- App name `pg` is refused at decode at `apps[<i>].id` by its identity rule, as `local` is, since PostgreSQL reserves role names beginning `pg_`
- Roles of unnamed requests are `<app>_<key>` with one `_`, and a migrator's `<spelling>_owner` takes 2
- Spellings of named requests name the work schema's own queues alone, so every name of one instance is distinct
- No name of an instance is `postgres`, `queue`, `template0`, `template1`, `public`, or `none`
- Accepted while it holds `kv()` alone, app `pg` would need a rename once it adds `postgres()`, changing its `pg_state:` prefix and losing its sessions
- Requests state a name only where they are shared, and a named request (`queue('uploads')`) belongs to the backend under its name
- Unnamed requests are private to their app and found by their app and key, `<app>.<key>`
- Routes, place rows, and set rows hold no identity, since a writer names none of them
- Refusals name a row by the fields that make it: a route by its host and path, a place row by its thing, a set row by its app

## [04]-[CHECK]

Each rule runs where what it reads is known:

| [INDEX] | [STAGE]  | [RULES]                                                                                     |
| :-----: | :------- | :------------------------------------------------------------------------------------------ |
|  [01]   | Decode   | Rules over one value: names, keys, identities, times, sizes, and lists of at least one item |
|  [02]   | Check    | Rules over what a writer stated alone that hold under every supervisor                      |
|  [03]   | Resolver | Rules that read a default or one supervisor's limits                                        |

- Check runs before resolve and fails a plan with its refusals, printing every refusal it finds
- Each refusal of check is the variant of the relation it breaks, naming its subjects
- Check asks for no store and no secret store, since both are derived
- Environments with machines are refused as `Unhonored` on their `machines` where the backend states no `network`
- Environments with machines are refused the same way where the backend's `forms` holds no object storage form

Check refuses as `Unresolved`, naming what refers, what it names, and the scope that lacks it:
- Apps in an environment's `apps`, set rows, or `serves` entries that the backend does not declare or that `apps` leaves out
- Place rows whose app `apps` leaves out, or whose process its app does not declare
- Place rows naming a container, a daemon, or an instance their environment does not hold
- Unresolved entries repeated within one instance's `serves` once, while a valid one repeated is read once, as a repeated app of `apps` is

Check refuses a named queue in `serves` as `Unhonored` by `By::Home`, since a queue sits in its receiver's database, wherever its home moves.

Check refuses a name of the backend as `Duplicate` of it by each app stating it, where a named bucket and a named queue share it or its statements differ in options.

Check returns the decoded document beside its refusals, and each `Unhonored` and `Cycle` refusal names the environment holding its subject, so a reporter finds each refusal's record with no second decode.

Apps with no `processes` run one implied `web` process, which no place row or route names: check refuses either as `Unresolved`, naming the row, the process, and its app, since no builder makes a reference to a row its writer never wrote.

## [05]-[REFUSALS]

`Refusal` holds one variant per relation, each naming its subjects as typed data and printing one sentence:

| [INDEX] | [VARIANT]    | [RELATION]                                        | [PRINTS]                                              |
| :-----: | :----------- | :------------------------------------------------ | :---------------------------------------------------- |
|  [01]   | `Value`      | Text against its rule, at its decode path         | `` `<text>` is not <rule> ``                          |
|  [02]   | `Duplicate`  | Identity or derived name stated more than once    | `<subject> is stated more than once, by <subjects>`   |
|  [03]   | `Unresolved` | Subject naming another its scope does not hold    | `<subject> names <name>, which <scope> does not hold` |
|  [04]   | `Unhonored`  | Field stated, defaulted, or left out, and refused | `<subject> holds <field>, <by>`                       |
|  [05]   | `Cycle`      | Daemon after itself through `after`               | `` `<daemon>` starts after itself, through `after` `` |

- `Duplicate` names its scope or each subject that yields the name, as a nonempty set, since a duplicate by no subject names nothing
- `Unhonored` names the field and what refuses it, never the refused value
- `Unhonored` and `Cycle` hold what holds their subject's record, as `Unresolved` holds its scope, and neither sentence prints it
- That holder is `local` or an environment for a thing it holds, and the backend for an app's own field, an environment's field, and a backend field
- Supervisors, PostgreSQL, a member's limit, or another statement refuse an `Unhonored` field
- New rules take a variant only for a relation none states, since nothing branches on a refusal but tests
- Kubernetes' field errors hold a dozen kinds that every rule of its API shares, and a variant per rule splits one relation into many
- `Field` holds `Replicas` and no option of a category, since every form of a category holds each of its options
- `By::Home` prints that a queue's home follows its receiver ("which its receiver's database holds")
- `Form`, `Category`, and `By` sit in `document`, a variant of `Form` per hosted form (`CloudflareR2`, `DopplerProject`)
- `Served` names what a form serves, a category or a slot (`SecretStore`), and `By::Twice` prints the one that more than one form of a list serves
- `By::Postgres` reads as an extension the member's image does not hold
- PGDG builds `pg_cron` for PostgreSQL 19, so words saying PostgreSQL cannot install an extension are false
- No `By` word names a name PostgreSQL holds or reserves, since equal names within one instance and a reserved word cannot arise

Where a refusal was written:
- Messages of a refused document name the file and line of the writer's source that wrote its value, in every declaring language, read from `written.json`
- Writers change a line of source, which a document path does not name
- Refusals at decode name the record nearest their path
- Refusals of check or of the resolver name the record holding the subject of their first refusal alone
- `Duplicate` names the last record holding its subject, its repeat, `Unresolved` or `Unhonored` the first, and `Cycle` its daemon's
- Records hold a subject whose identity is their `id`, and an app's key, variable, process, place row, or set row is its app's
- Route records are their zone's, and a subject no record holds names the backend's record
- Runs that wrote no map print each refusal's sentence alone
