# [DESIGN]

How the product behaves, by subject: what the engine does with each thing a consumer declares, what it refuses and where, and each name, default, and limit, with the reason where a choice could be reversed.

## [01]-[MODEL]

What each part of the product is called, which kinds a consumer declares, the levels a backend divides into, and how a form is chosen for each request.

### [01.1]-[VERDICT]

Every part of the product runs in production somewhere, and no system joins all parts:
- Requests separated from forms chosen per environment exist in Radius, Score, Crossplane, and Humanitec
- App models written in a general-purpose language exist in Aspire, Encore, and SST
- Machines declared whole in code exist in NixOS, with unattended install and deployment by Git push
- Machines, containers, secrets, and a code host declared in one language with plan and drift exist in Alchemy
- PostgreSQL with extensions, pooling, and backup preset exists in Pigsty and CloudNativePG
- One definition feeding development, test, and deployment exists in Aspire and Encore
- Reconciliation without typed commands exists in comin, Crossplane, and Pulumi Deployments
- Values of one module accepted by a field of another, with no glue module, exist in Dagger
- One app model on plain machines and on K3s exists in Dokku

Limits of each system decide what remains to build:
- Radius, Crossplane, and CloudNativePG run on Kubernetes and declare in YAML, and Score declares in YAML and applies nothing
- Aspire and Encore model app and resources, and neither declares a rented machine or repository settings
- NixOS covers machine and services in Nix, and hosted vendors and repository settings sit outside it
- Pigsty covers PostgreSQL on Linux through Ansible inventory files
- Alchemy serves TypeScript alone and drives each vendor API through its own generated client

No system holds vendor resources, machines, a catalog with a self-hosted and a hosted form per member, apps built into images, sandboxes, and fixtures, on rented or owned Linux machines, with a cluster or without one, in every language a consumer writes.

### [01.2]-[TERMS]

Words for each part, with the field term each stands for:

| [INDEX] | [PLAIN_WORD]                | [FIELD_TERM]          | [MEANING]                                                                 |
| :-----: | :-------------------------- | :-------------------- | :------------------------------------------------------------------------ |
|  [01]   | Host, VPS                   | Machine               | Linux system with an address, rented or owned                             |
|  [02]   | Container for a tool        | Application container | One prebuilt program per container                                        |
|  [03]   | Container as a whole system | System container      | Full Linux distribution sharing a kernel with its machine                 |
|  [04]   | Database and its kind       | Backing service       | Service an app consumes over a network                                    |
|  [05]   | Kind of thing               | Resource type         | Interface a request names, with inputs and connection outputs             |
|  [06]   | Self-hosted or hosted       | Implementation        | How one resource type is made in one place                                |
|  [07]   | Who supplies it             | Capability provider   | Vendor or own machine behind an implementation                            |
|  [08]   | Whole set of ready things   | Catalog               | Resource types with their implementations                                 |
|  [09]   | App                         | Workload              | Built program with its resource requests                                  |
|  [10]   | Where it runs               | Compute environment   | Target that takes workloads (machine group, vendor functions)             |
|  [11]   | Setup for a purpose         | Environment           | Named place with its choices of form                                      |
|  [12]   | How long a thing stays      | Lifetime              | When a thing stops existing: ephemeral, expiring, or stable               |
|  [13]   | Making reality match        | Reconciliation        | Agent observes actual state and applies desired state                     |
|  [14]   | Reality moved               | Drift                 | Gap between actual resources and recorded state                           |
|  [15]   | Nginx and its kind          | Reverse proxy         | Server that takes public requests and forwards each to an app             |
|  [16]   | Site                        | Route                 | Host name and path sent to one app port, with its certificate             |
|  [17]   | Background process          | Daemon                | Program a host's own supervisor starts, keeps running, and stops          |
|  [18]   | Background work of an app   | Worker process        | Process type that handles tasks apart from HTTP requests                  |
|  [19]   | How a thing is kept running | Keep                  | Value that states start, restart, attempts, readiness, and stop           |
|  [20]   | What an app is built on     | Base                  | Ecosystem an app's source names, with its package manager and base images |

Words this design uses in place of field terms:
- Part is a backing service, category a resource type, member each product that fills one, form an implementation, and app a workload
- Member, form, and instance are separate: a member fills a category, a form is how it is made in one place, an instance is one running part
- Radius calls a form a recipe, Score a provisioner, Humanitec a resource definition, and Crossplane a composition
- Repository, DNS zones, private network, secret store, store of state, and registry are a backend's derived resources, which no field names
- Keep is a word of this product, for one value that each supervisor reads in its own form

Twelve-factor states the central split: app code makes no distinction between a locally run service and a third-party one, and a deploy swaps one for another by changing a resource handle in configuration. CNCF states the same for a platform: providers maintain backing implementations, and a platform is a thin consistent layer over them. Score draws the remaining line between workload configuration an app owns and infrastructure configuration a platform owns.

### [01.3]-[KINDS]

Kinds a consumer declares or uses, each usable alone:

| [INDEX] | [KIND]      | [HOLDS]                                            | [CARRIED_BY]                | [PRODUCES]                           |
| :-----: | :---------- | :------------------------------------------------- | :-------------------------- | :----------------------------------- |
|  [01]   | Backend     | Network, each category's form, apps, environments  | Engine, at apply            | Backend facts and credentials        |
|  [02]   | Machine     | Capacity alone: a vendor value or an owned address | Engine, at apply            | Address and endpoint                 |
|  [03]   | Environment | Zone, machines, `scheduling`, `forms`, `place`     | Engine, at resolve          | Form and placement of each part      |
|  [04]   | Part        | Catalog member with its defaults and forms         | Engine, at apply            | Instances, shares, connection values |
|  [05]   | App         | Source, needs, settings, and processes             | Engine, at apply            | Image, routes, releases              |
|  [06]   | Container   | Image, values, a lifetime, and `keep`              | Engine, at apply or at once | Container value                      |
|  [07]   | Daemon      | Command a host's own supervisor runs, with `keep`  | Engine, by a supervisor     | Daemon value                         |
|  [08]   | Operation   | Connect, logs, exec, sandbox, and plan by name     | Engine, at once             | Sessions, reports, sandboxes         |
|  [09]   | Fixture     | Part value started for one test                    | Engine, for one scope       | Connection values                    |
|  [10]   | Worker      | Handler and its source                             | Worker library              | Background work done                 |
|  [11]   | Vendor      | Machines, code host, DNS, secrets, hosted forms    | Engine, at apply            | Vendor values and form values        |

Rules that keep kinds apart:
- No kind holds logic of another: workers know nothing of infrastructure, and daemons know nothing of containers
- Workers and daemons are uncoupled, and a daemon holds a worker only on a host with no Docker
- Kinds join through fields alone: a field of one kind accepts a plain value another kind produces, with no glue module between them
- Each field has a default, and a consumer of one kind never declares another to use it
- Each vendor integration is a vendor module a consumer imports, and a consumer passes values it produces, never an adapter for a vendor
- Daemon and keep are separate words for separate concepts: a daemon is a kind launchd on a Mac or systemd on Linux runs, and keep is a value
- Daemons and containers take the whole `keep`: `start`, `restart`, `attempts`, `ready`, and `stop`
- App processes take `ready` and `stop` of `keep` alone, since each restarts whenever it exits under every `scheduling`
- Runs of a process to completion are `once`, since workload controllers force a restart policy of always
- Instances hold no `keep`, and an instance's member holds how it is kept

Dagger shows the join: its modules accept a `Service` or `Container` of another module through a constructor argument. Aspire adds each resource kind as its own package beside one AppHost file, Radius keeps resource types apart from environments, and NixOS keeps modules apart from a machine's configuration.

Consumers hold rows and nothing else. A consuming repository states the backend's network and forms, machine rows, and environment rows in one place and app rows beside each app, and each change is one small edit:
- New machine: one machine row
- New environment: one environment row
- New app: rows in its own folder, and one line at root
- New member of a category: one catalog member
- Self-hosted to hosted: one value under `forms` of the backend or an environment, or one `place` row, with the move the plan derives
- Machines to cluster: one word of `scheduling`, with the move the plan derives

Logging is the comparison for every kind: a program configures a logger once where it starts, and code logs through one interface without knowing a destination. A backend states values once where it starts, and code that needs a machine, a container, a daemon, or a worker receives one configured.

### [01.4]-[LEVELS]

Levels of a backend and what a declaration at each one states:

| [INDEX] | [LEVEL]     | [STATES]                                                   | [DEPENDS_ON]       |
| :-----: | :---------- | :--------------------------------------------------------- | :----------------- |
|  [01]   | Backend     | Private network and each category's form, the rest derived | Vendor credentials |
|  [02]   | Machine     | Name, and a vendor value or an address of an owned machine | Backend            |
|  [03]   | Environment | Name, zone, machines, `scheduling`, `forms`, `place`       | Machines, catalog  |
|  [04]   | Instance    | One running part (PostgreSQL server `main`)                | Environment        |
|  [05]   | App         | Source, needs, settings, and processes                     | Environment        |

Rules that separate levels:
- Machines hold capacity alone, and a machine row names no service
- Machines are in one environment each
- Environments place instances on machines or at vendors, and own them
- Apps request a share of an instance (database on a server, bucket in a store, key prefix in a cache), never a server
- Instances outlive every app that takes a share of them, since data outlives apps and a share isolates its app
- Instances are derived from requests, and an explicit instance replaces the derived one of its member in that environment
- App rows state no instance class: a dedicated instance is a second instance whose `serves` names that app
- `place(thing, { on, replicas })` is the one placement word, and what no `place` row places the engine places by capacity and records
- Every app of a backend runs in every environment, and `apps` of an environment narrows that
- Catalog members hold every setting a writer never repeats (version policy, ports, roles, tuning, backup, metrics)
- Each level reads outputs of its dependency alone: apps read connection values, instances machine facts, machines backend facts

Score separates share from server in its default provisioners: `postgres` provisions a database on a shared instance and `postgres-instance` a dedicated one. Aspire draws the same levels as a server resource with child database resources.

Ten machines for unrelated purposes are ten machine rows and as many environments as purposes, since an environment groups machines with choices of form. `on` of a `place` row accepts a machine value, so each language's compiler checks that a named machine exists, swapping a machine edits that one value, and a hundred machine rows are a hundred values that field accepts.

```mermaid
flowchart LR
    rows["App rows"] -->|part and options| request["Request"]
    request --> choice{"Form"}
    environment["Environment rows"] -->|scheduling, forms, place| choice
    catalog["Catalog member"] -->|forms| choice
    choice -->|self-hosted, machine| placed["Instance in a container on a machine"]
    choice -->|self-hosted, cluster| scheduled["Instance as a StatefulSet in a cluster"]
    choice -->|hosted| bought["Instance at a vendor"]
    placed --> share["Share"]
    scheduled --> share
    bought --> share
    share -->|connection values| rows
```

### [01.5]-[DECLARATIONS]

Choice of form for a request follows one order, most specific winning:
1. Form value for its category under `forms` of its environment
2. Form value for its category under `forms` of the backend
3. Self-hosted form its catalog member states for that environment's `scheduling`, or the sole form of a member that has one

- `on` of a `place` row naming a hosted form value puts that one instance at its vendor, and every other instance keeps its category's form
- `forms` of the backend and of an environment, and `on` of a `place` row, are the one statement of a hosted form
- No form follows from which vendors a definition names
- Radius applies the same order to parameters, environment values overriding recipe-pack values, and Humanitec to definitions

Consequences for a writer:
- App rows never name a form, vendor, machine, port of a part, or credential
- One value under the backend's `forms` moves one category in every environment, and one under an environment's `forms` moves it there alone
- Options a form lacks fail planning with part, option, and form named, before any change applies
- Each refusal names the file and line of the writer's TypeScript or Python source that wrote its value
- Options that some forms lack are marked on their field in the engine, and each generated builder's doc comment holds that mark
- Hosted forms take the options of their vendor's service this product integrates, and no raw provider setting passes through
- Categories left out of every app and every environment create nothing

Connection values and settings reach a process as environment variables under one prefix:
- Connection values are `ZIRBANA_<KEY>_<PROPERTY>`, from an app's `needs` key and one property of its category (`ZIRBANA_DB_URL`)
- Settings and secrets are `ZIRBANA_<SETTING>`, with an environment's `set` rows applied, and a plan refuses a missing secret by name
- Keys and setting names are written in upper case with an underscore at each word boundary
- Connection values and settings share one namespace, and distinct names that yield one variable are refused at check
- `secret()` whose variable is the root key's or an owned machine's key's is refused at check, naming both
- Prefix `ZIRBANA_` keeps every name clear of `PATH`, `HOME`, and an app's own variables, as SST prefixes its links and Aspire its resources
- OpenTelemetry's own variables reach every app process beside them under their standard names, since no SDK reads a prefix
- App code reads them with names and types of its own language, and no project commits generated output for it
- Declared containers map part outputs to the variable names their image reads, through their `env`

Each category has one list of properties that every member of it emits, ending in `TLS`, modelled on Aspire's connection properties:

| [INDEX] | [CATEGORY]                | [PROPERTIES]                                                                         |
| :-----: | :------------------------ | :----------------------------------------------------------------------------------- |
|  [01]   | Relational database       | `HOST`, `PORT`, `USER`, `PASSWORD`, `DATABASE`, `URL`, `POOL_URL`, `READ_URL`, `TLS` |
|  [02]   | Analytical database       | `HOST`, `PORT`, `USER`, `PASSWORD`, `DATABASE`, `ENDPOINT`, `TLS`                    |
|  [03]   | Cache and key-value store | `HOST`, `PORT`, `USER`, `PASSWORD`, `PREFIX`, `URL`, `TLS`                           |
|  [04]   | Object storage            | `ENDPOINT`, `REGION`, `BUCKET`, `ACCESS_KEY_ID`, `SECRET_ACCESS_KEY`, `TLS`          |
|  [05]   | Queue                     | `STORE`, `URL`, `NAME`, `TLS`                                                        |
|  [06]   | Stream                    | `STORE`, `URL`, `NAME`, `APP`, `TLS`                                                 |
|  [07]   | Mail                      | `STORE`, `URL`, `NAME`, `FROM`, `TLS`                                                |
|  [08]   | Identity                  | `ISSUER`, `DISCOVERY_URL`, `JWKS_URL`, `AUDIENCE`, `TLS`                             |
|  [09]   | Identity sign-in client   | Identity's list, `CLIENT_ID`, `CLIENT_SECRET`, `CALLBACK`, and `SCOPES`              |
|  [10]   | Another app's process     | `HOST` and `PORT`, no `URL`, named by a `needs` key holding its reference            |

`POOL_URL` is a pooled endpoint and `READ_URL` a read-only one.

## [02]-[DOCUMENT]

Every definition prints one JSON document, and the engine decodes it with the Rust types that describe it, checks it, and resolves it.

### [02.1]-[ENCODING]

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
- Each slot taking a vendor's or a member's value is a plain closed enum of its forms in crate `document`, above `catalog` and `providers`
- Option types of each form stay in their owner's file of `catalog` or `providers`
- Only a closed enum keeps a refused field's path and lets the description reader refuse a second variant of one tag
- `network`, each value of `forms`, and each machine's capacity decode as serde's derived externally tagged enums, which keep the variant's key
- Forms refused in a slot are refused at their own path, one segment past the slot (`capacity.ssh`)
- Relative paths of `file(...)` read from the folder of the definition file that states them, so a definition reads one file from any working folder

Sources, requests, and settings are tagged values under the same rule:

| [INDEX] | [VALUE] | [WORDS]                | [KEYS]                                                         |
| :-----: | :------ | :--------------------- | :------------------------------------------------------------- |
|  [01]   | Source  | None                   | `node`, `python`, `dotnet`, `rust`, `files`, `image`           |
|  [02]   | Request | `cache`, `kv`, `queue` | `postgres`, `bucket`, `stream`, `queue`, `receive`, `identity` |
|  [03]   | Setting | `secret`               | `setting`, holding its default as text                         |

- Requests whose builder takes options alone (`postgres`, `bucket`, `stream`, `identity`) are one key holding their fields
- Documents that write the word of such a request alone are refused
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

### [02.2]-[NAMES]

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
- Keys of `needs` or `settings` become variable names
- Keys are refused for every app in any language where any language's app file reserves the name it spells the key by
- `toJSON` is reserved, since a record's own `toJSON` would shadow the one that hides each secret
- Keys whose snake case is a keyword of Python 3.15 or of Rust's 2024 edition, `str`, or `field` are reserved
- Keys whose upper camel case names a member of C#'s `Resources`, or opens with a category's name and ends `Values` as each of its records does, are reserved
- Keys of `processes` are names, since a process becomes a container name
- Container's `image` meets the image rule and an app's `image(reference)` the reference rule, each read by `oci-spec`'s grammar
- Each text reaching a command line, a process's arguments or variables, or a path refuses a NUL at decode, since no process argument holds one

### [02.3]-[IDENTITIES]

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
- Spellings of named requests name a pgmq queue alone, so every name of one instance is distinct
- No name of an instance is `postgres`, `queue`, `template0`, `template1`, `public`, or `none`
- Accepted while it holds `kv()` alone, app `pg` would need a rename once it adds `postgres()`, changing its `pg_state:` prefix and losing its sessions
- Requests state a name only where they are shared, and a named request (`queue('uploads')`) belongs to the backend under its name
- Unnamed requests are private to their app and found by their app and key, `<app>.<key>`
- Routes, place rows, and set rows hold no identity, since a writer names none of them
- Refusals name a row by the fields that make it: a route by its host and path, a place row by its thing, a set row by its app

### [02.4]-[CHECK]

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
- Named queues in `serves` that no app requests
- Unresolved entries repeated within one instance's `serves` once, while a valid one repeated is read once, as a repeated app of `apps` is

Check refuses a name of the backend as `Duplicate` of it by each app stating it, where a named bucket and a named queue share it or its statements differ in options.

Check returns the decoded document beside its refusals, and each `Unhonored` and `Cycle` refusal names the environment holding its subject, so a reporter finds each refusal's record with no second decode.

Apps with no `processes` run one implied `web` process, which no place row or route names: check refuses either as `Unresolved`, naming the row, the process, and its app, since no builder makes a reference to a row its writer never wrote.

### [02.5]-[REFUSALS]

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
- `Field` holds `Replicas` and no option of `bucket`, since every object storage form holds every bucket option
- `By::Form(<form>)` prints which form does not hold a field ("which `<form>` does not hold")
- `Form` and `Category` sit in `types` beside `By`, which `document` and `providers` depend on, a variant of `Form` per hosted form (`CloudflareR2`, `DopplerProject`)
- `Served` names what a form serves, a category or a slot (`SecretStore`), and `By::Twice` prints the one that more than one form of a list serves
- `By::Postgres` reads as an extension the member's image does not hold
- PGDG builds `pg_cron` for PostgreSQL 19, so words saying PostgreSQL cannot install an extension are false
- No `By` word names a name PostgreSQL holds or reserves, since equal names within one instance and a reserved word cannot arise

Where a refusal was written:
- Messages of a refused document name the file and line of the writer's TypeScript or Python source that wrote its value, read from `written.json`
- Writers change a line of source, which a document path does not name
- Refusals at decode name the record nearest their path
- Refusals of check or of the resolver name the record holding the subject of their first refusal alone
- `Duplicate` names the last record holding its subject, its repeat, `Unresolved` or `Unhonored` the first, and `Cycle` its daemon's
- Records hold a subject whose identity is their `id`, and an app's key, variable, process, place row, or set row is its app's
- Route records are their zone's, and a subject no record holds names the backend's record
- Runs that wrote no map print each refusal's sentence alone

## [03]-[DECLARING]

Every declaring package turns a definition in its language into one document: a kernel written by hand, and builders generated from the engine's annotated Rust types, committed in the package and checked in CI.

### [03.1]-[PACKAGES]

- Engine is written in Rust, and every builder of every declaring package is generated from the engine's types
- Fields, defaults, and closed sets of words cannot differ between languages
- Declaring is built for TypeScript first, then Python and C#, then Rust
- Kernels hold the value and reference model and the runner, which their package's own tests and checks read
- Later languages cost a kernel and a generator target each
- No general client generator is used, since a consumer writes builders (`postgres({...})`) and no such generator writes those
- `cargo xtask write` writes the description and every generated file, and its check mode runs in CI
- Each generated TypeScript and Python file opens with a header naming `cargo xtask write`
- Every generated file, the description among them, is marked `linguist-generated`

### [03.2]-[DESCRIPTION]

`zirbana.schema.json` at the repository root is the description every generator reads: the JSON Schema schemars derives from the document's types, with `x-zirbana` roles set by `extend`. Per builder it states its name, its module, its positional fields, which fields refer to which kind, closed sets, the defaults its type holds with no context, and the forms that hold each option. A shape with no builder of its own is exported by the first module.

| [INDEX] | [ROLE]     | [VALUE]                        | [MARKS]                                                                 |
| :-----: | :--------- | :----------------------------- | :---------------------------------------------------------------------- |
|  [01]   | `builder`  | `{ name, module, positional }` | Shape or variant a builder makes, with its positional fields in order   |
|  [02]   | `identity` | None                           | Field holding its thing's identity, taken by position as the name       |
|  [03]   | `kind`     | `{ word, part }`               | Text that is an identity of that kind, its builder taking `part`        |
|  [04]   | `key`      | Field of a builder             | Field printed as the key under which that builder's map holds the value |
|  [05]   | `attach`   | Shape                          | Map whose rows its builder returns with a reference of that shape       |
|  [06]   | `uncalled` | Shape                          | Field taking a builder of that shape passed uncalled, printed as a word |
|  [07]   | `fill`     | `version`                      | Field its builder fills, `schema` with its package's version            |
|  [08]   | `forms`    | Words of `forms`               | Option of a category a vendor's form serves, with each form holding it  |

- Each option of a category a vendor's form serves takes `{ "forms": [<word>, ...] }`, listing each word whose form holds it
- Options no form holds take `[]`, and every self-hosted member holds every option
- One exhaustive `const fn holds(form: Form) -> &'static [BucketOption]` of `document` feeds both the role and the resolver's refusal
- Each generated doc comment ends its field's text with one sentence, as "Held by every self-hosted form, and by `cloudflare.r2`."
- Lists of `[]` end it with "Held by every self-hosted form alone."
- Lists per option whose silence meant every form would let a new form claim each option unread
- Exhaustive functions fail to compile until they answer a new form

Description reader refuses, naming the builder and the field:
- Modules that declare one builder twice, since TypeScript refuses a second function of one name, and one name for more than one thing of one module
- Positional fields the shape lacks, its builder fills, or names twice, and required fields after a positional one that can be left out
- Identities the builder does not take by position, and an identity on a shape that holds no kind
- Tags with a word and a record whose record holds other than one plain positional field and options after it
- Builders no JavaScript identifier names or strict JavaScript reserves
- Parameters some language cannot spell, and parameters some language spells alike
- Kinds no builder makes, and kinds whose builders make different shapes
- Kinds a field refers to whose builder holds the identity elsewhere than field `id` of an untagged record, where each kernel reads it
- Modules whose last segment no JavaScript identifier spells, and two modules of one last segment, the name each language exports a module by
- References whose sibling `required` names a field the shape holds as no optional field, or one under a tag key Python spells no class field by
- Attached maps whose builder tags what it makes or cannot make the reference of its own identity and a key, as `Unattached`
- Attached maps their builder can leave out under a key Python spells no class field by, as `Unattached`
- `key` fields that no builder holds as a map, or that more than one builder holds as maps of different values
- Uncalled words no builder of that shape makes, and unions holding themselves with no record, list, or map between
- Every refusal of one description in one run, and a check that reads what an earlier check built runs once that check passes

### [03.3]-[BUILDERS]

Modules:
- Module `zirbana` holds every builder but a vendor's, each tagged by its own word, and no source, request, or setting holds a mark
- Kernel builders are `backend`, `machine`, `environment`, `ssh`, `instance`, `place`, `route`, `set`, `app`, `container`, `daemon`, and `file`
- Sources are `node`, `python`, `dotnet`, `rust`, `files`, and `image`, and settings `setting` and `secret`
- Requests are `postgres`, `bucket`, `cache`, `kv`, `stream`, `queue`, `receive`, and `identity`
- Each vendor is module `zirbana/<vendor>` of builders named for their resource, and no hand-written file changes per vendor
- Vendor modules are `export const <vendor>` under one `"./*"` export pattern in TypeScript
- Vendor modules are modules in the root `__all__` in Python and static classes in C#
- Modules hold one builder per name, and one builder serves a word and a record of one tag, printing the word when its optional argument is absent
- `queue()` beside `queue('uploads')`, and `cloudflare.r2()` in `forms` beside `cloudflare.r2('<bucket>')` as a `backup`, are one builder each

Each builder takes by position what its sketch passes by position, and every other field as an option:

| [INDEX] | [BUILDER]                       | [POSITIONAL]                  |
| :-----: | :------------------------------ | :---------------------------- |
|  [01]   | `backend`, `environment`        | Name                          |
|  [02]   | `machine`                       | Name, capacity                |
|  [03]   | `app`                           | Name, source                  |
|  [04]   | `container`, `daemon`           | Name                          |
|  [05]   | `instance`                      | Part's builder uncalled, name |
|  [06]   | `place`                         | Thing                         |
|  [07]   | `route`                         | Target                        |
|  [08]   | `set`                           | App, values                   |
|  [09]   | `node`, `python`, `rust`        | Folder                        |
|  [10]   | `dotnet`                        | Project                       |
|  [11]   | `files`                         | Folder, base                  |
|  [12]   | `image`                         | Reference                     |
|  [13]   | `queue`                         | Name                          |
|  [14]   | `receive`                       | Queue                         |
|  [15]   | `setting`                       | Default                       |
|  [16]   | `file`                          | File                          |
|  [17]   | `expiring`                      | Time                          |
|  [18]   | `cloudflare.zone`               | Domain                        |
|  [19]   | `backblaze.b2`, `cloudflare.r2` | Bucket                        |

- `ssh`, every other request, `secret`, and each vendor's `server`, `tailnet`, and `project` take options alone
- `files` takes the base whose build it serves as its second positional argument in every language, `files('dist', node('./apps/docs'))`
- Documents print that base as `from`, a keyword of Python, so no field needs a reserved word
- Lists of at least one item are plain sequences in Python (`command=["exporter"]`), as every other list is
- Engine refuses an empty list of at least one item at its field's path
- Python builders take positional fields as positional-only parameters and options as keyword-only ones
- Python parameters spelling a keyword take a trailing `_`

Each builder is one generated function whose signature is its runtime's and whose body is a record of kernel calls, one per field step:
- Description decides each step: an identity, a reference, a row, an uncalled word, a keyed value, or an attach
- Each step refuses at the writer's call a value no builder of its kind returned, naming builder and field
- Definitions run with no type checker, so a wrong value passed unrefused would reach the document
- No kernel interprets rows, and no stub stands apart from its body
- Python names a builder from a `def` alone, and a body is checked against its declaration only where it is written
- C# and Rust need a body per builder
- Projection in the engine fails `keyed`, which needs object identity

References:
- Fields referring to a kind print the identity of a value a builder of that kind returned, so each compiler checks that a named thing exists
- References hold an identity independent of their target's construction, so a pair of apps can each name the other's process
- Resolver checks that each reference meets exactly one compatible target
- Process references print `{ "app": "app:<name>", "process": "<name>" }`
- `place` and `route` read a process reference that the `app` builder attaches to each process row outside what it prints
- Rows a writer passes hold neither their app nor their name, and a process name as text loses the compiler's check
- `App.processes` holds `"x-zirbana": { "attach": "ProcessReference" }`, and the `app` builder copies each row and attaches its reference
- References are a `unique symbol` key in TypeScript, a `reference` slot of a `dict` subclass in Python, and a `[JsonIgnore]` property in C#
- Each language's own JSON writer leaves its carrier out of the printed document
- Rows no `app` returned are refused at compile time in TypeScript and C# and at run time in Python

Keyed values:
- `env` of a source holds `"x-zirbana": { "key": "settings" }`, naming `settings` of the `app` builder, whose record holds it and `env` below it
- `app` prints the key whose value is the same object (`===`, `is`, `ReferenceEquals`)
- Words a key holds (`secret()`) are a `String` object per call in TypeScript, typed `Distinct<word>`, which `tsc` refuses to compare to a word
- Where no key or more than one holds that object, `app` prints the value as passed, which the document refuses at its path
- `database` of a queue or a `receive` holds `{ "key": "needs" }` and prints the key of the PostgreSQL request passed the same way

### [03.4]-[DEFINITION_RUN]

Every definition is a module whose backend value its declaring package's runner writes as one document, and declaring needs no live protocol, since a declaration is plain data and passes no handle or callback:

| [INDEX] | [FILE]       | [BACKEND]                           | [STARTED_AS]                                                           |
| :-----: | :----------- | :---------------------------------- | :--------------------------------------------------------------------- |
|  [01]   | `backend.ts` | Default export                      | `node --input-type=module --eval 'await import("zirbana/definition")'` |
|  [02]   | `backend.py` | One module-level `backend(...)`     | `python3 -m zirbana.definition`                                        |
|  [03]   | `backend.cs` | Value passed to its one `Emit` call | `dotnet backend.cs <command>`, starting the engine `Zirbana` holds     |

- Engine starts a TypeScript or Python definition in its folder with its file as the last argument, the runtime found on `PATH`
- Scripts of npm and `uv run` each put that runtime first on `PATH`
- Runner is a file of the declaring package, which each runtime resolves from the consumer's environment as the definition resolves `zirbana`
- Eval imports the runner `ZIRBANA_RUNNER` names before `zirbana/definition`, and npm's `bin` launcher names its own copy's there
- Launcher's runner lets `npx`, `pnpm dlx`, and a folder with no `node_modules` above it run a definition
- Eval form runs alike in Node, Bun, and Deno, where a preload does not
- Engine removes `NODE_OPTIONS` for Node, which can turn type stripping off
- Engine removes `PYTHONSAFEPATH`, which takes the definition's folder off the module path, for Python
- Engine removes `PYTHONINSPECT`, which prints the runner's own `SystemExit` after a failing definition's traceback, for Python
- Node's warnings, the one a `package.json` with no `type` draws included, reach stderr as `node backend.ts` prints them
- Backend of a Python definition is its one module-level value `backend(...)` returned, under any name, and the definition calls no `emit`
- Python runner refuses a file holding no backend or more than one, naming what it found
- Python writers write no call a TypeScript writer does not, whose default export is a value the runner reads
- Dagster and Airflow find what a Python file declares by type among its module-level values
- C# definitions are one-file programs that name `Zirbana` and its version on their first line
- Folders holding both `backend.ts` and `backend.py` are refused, naming both
- No variable of `npx` or `uv run` names the writer's language, and the folder is what a writer edits

Files:
- Engine creates a folder for each run and names it in `ZIRBANA_OUTDIR`
- Runner creates `document.json` and `written.json` in that folder, each once and exclusively
- `written.json` maps each record's path in the document to the file and line of the writer's source where its builder was called
- Engine reads both after the definition exits 0 and neither after any other status
- Run exiting 0 with its map absent or undecodable fails with status 78, naming the definition and its map of records' sites
- Run folder goes, with whatever the definition wrote into it, once the run ends, a definition killed after writing included
- Run folders are named `zirbana-<pid>-`, and each run first removes those of its user whose engine no longer runs, so an interrupted run's folder goes at the next
- Folders hold in Node, Bun, Deno, and Python with nothing to drain while the engine waits
- No descriptor in a folder is one a spawn on another thread inherits, and a pipe or a socket needs the engine to read while it waits
- Descriptors past 2 failed in Deno and stayed open across another thread's spawn
- Folders cost Node's and Deno's permission models a write grant for one folder

Each runner:
- Imports the definition as a module, so `import.meta.main` is false and `__name__` is the file's stem, and writes no bytecode beside it
- Runs a Python file from its source as a module of its stem in `sys.modules`, so no package or bytecode of that name stands in for it
- Keeps that `sys.modules` entry, which a pickle of a class needs
- Finds its backend among module-level values, a lazy import's included, each read by `getattr`
- Refuses a backend JSON cannot hold before writing either file
- Reports a throw while the definition evaluates after stdout and stderr drain, stdout flushed first, and ends with status 1
- Node's runner waits until no stream handle holds a pending write, the definition's own handle on descriptor 2 included
- It then writes its report to descriptor 2 and exits
- Throws after the definition evaluated keep the run's status, and timers or handles the definition leaves hold no run open
- Rejection the definition leaves unhandled is reported and fails the run with status 1, as plain Node ends on one
- Reports it in Python as `python backend.py` does, through `sys.excepthook` from the writer's first frame
- Reports it in Node as `console.error` prints the error
- Node drops pending pipe writes on `process.exit` and on an uncaught throw, and its own report of one stops at 64 KiB on a macOS pipe

Positions of records:
- TypeScript kernel's position of a record is the first frame outside the declaring package whose file is a path
- Frames of `new Function`, `eval`, or a `vm` context name no file and are skipped
- Kernel holds each record's stack behind a function, and the runner reads its frames under one swap of `Error.prepareStackTrace`
- Writers' logs of a record format no stack
- Tail calls drop the builder's frame in Bun, so a fixed index names the wrong frame there, and Pulumi's Node SDK takes the first user frame
- Python's kernel holds each record as a `dict` subclass with its site, the first frame outside the package whose file is a path
- Process row's site is the line where its `app(` call starts, since a `dict` literal holds no site of its own
- Python's `keyed` copies a builder's record with `copy.copy`, keeping its type and site

Exit statuses tell failures of a definition apart, and the definition's own stdout reaches the engine's stderr:

| [INDEX] | [STATUS] | [MEANS]                                                          |
| :-----: | :------: | :--------------------------------------------------------------- |
|  [01]   |    66    | Folder holds no definition                                       |
|  [02]   |    77    | Definition cannot be read                                        |
|  [03]   |    74    | Folder in the definition's place                                 |
|  [04]   |    69    | Runtime cannot start, named                                      |
|  [05]   |    78    | Both definitions, a definition that fails, or no document or map |
|  [06]   |    65    | Document refused                                                 |

## [04]-[BACKEND_AND_ENVIRONMENT]

Every backend is one root value holding its private network, each category's form, its apps, and its environments, and every other fact of a backend is derived from those values.

### [04.1]-[ROOT]

Fields of the root, each holding what its writer stated:

| [INDEX] | [FIELD]        | [HOLDS]                                     | [UNSTATED]                                                |
| :-----: | :------------- | :------------------------------------------ | :-------------------------------------------------------- |
|  [01]   | `network`      | Tailnet value every machine and CI join     | None, refused once an environment has machines            |
|  [02]   | `forms`        | Form values, at most one per category       | Each category's self-hosted form                          |
|  [03]   | `apps`         | App values, each imported from its folder   | None                                                      |
|  [04]   | `environments` | Environment values beside `local`           | None                                                      |
|  [05]   | `local`        | `docker`, `containers`, and `daemons`       | Exists unstated, this computer                            |
|  [06]   | `displayName`  | Name each recipient and passkey holder sees | Each environment's zone, the backend's name under `local` |

- Backends with machines state `network` and an object storage form in `forms` with their first machine, so a second machine adds no row
- Check refuses an environment holding machines where `network` or an object storage form is missing, naming that environment's `machines`
- No field names the repository, the registry, a DNS account, or where stored state sits: each is a slot derived from the values above
- Backends with `local` alone state neither `network` nor `forms`, and their stored state sits in files under the user's home
- `local` holds `docker`, `containers`, and `daemons`, and `docker` holds `cpus`, `memory`, and `start`
- Fields enter `local` or `docker` only with a consumer that needs them
- `local` is an environment every backend has, its one implied machine is this computer, and no named environment takes the name `local`

App rows sit beside each app in its own folder, so a change edits one small place:
- New machine: one `machine(...)` value in its environment's `machines`
- New environment: one environment value
- New app: rows in its own folder, and one line in `apps` at the root
- Self-hosted to hosted: one value in `forms` of the backend or an environment, or one `place` row, with the move the plan derives
- Machines to cluster: one word of `scheduling`, with the move the plan derives

### [04.2]-[SLOTS]

Each slot of the backend takes its form from the root's values, and no resolution reads which vendors a definition names:

| [INDEX] | [SLOT]              | [FORM_FROM]                                                        | [WITH_LOCAL_ALONE] |
| :-----: | :------------------ | :----------------------------------------------------------------- | :----------------- |
|  [01]   | Repository          | Git remote `origin` of the repository holding the definition       | Unused             |
|  [02]   | DNS                 | `zone` of each environment                                         | Unused             |
|  [03]   | Stored state        | Bucket `<backend>-state` at the backend's object storage form      | Files under home   |
|  [04]   | First backup target | Backend's object storage form                                      | Unused             |
|  [05]   | Registry            | Derived per `scheduling` of each environment                       | Unused             |
|  [06]   | Secret store        | Age records in the state bucket, or `doppler.project()` in `forms` | Files under home   |
|  [07]   | Private network     | `network`                                                          | Unused             |

- Each slot's value is recorded at the first apply and printed by that plan, and a later change of one is a move the plan shows
- Engine names each bucket it makes after the backend, so an object storage form under `forms` takes no bucket
- Key of the state bucket sits outside the secret store, since the secret store's self-hosted form is records in that bucket
- Secret store holds secret values, each vendor's credential, the root key of stored state, and each owned machine's key
- Vendor credentials are held under the variable names their provider reads (`DIGITALOCEAN_TOKEN`), and no field repeats one
- Under `'machine'` the registry is the deploying computer's, tunnelled to each machine over SSH, and under `'cluster'` it is K3s's own

Repository is the one Git remote `origin` names, imported and never created:
- No field holds its visibility or merge methods, so GitHub's live values of both stay
- Engine holds all 3 merge flags under `ignore_changes`, since GitHub's provider writes `true` for each one unset
- What an import followed by an apply does to unset fields is read from the provider's and its SDK's source, and never run

### [04.3]-[FORMS]

Form of a category for one instance follows one order, most specific winning:
1. Form value `on` of a `place` row that places that instance
2. Form value of its category under `forms` of its environment
3. Form value of its category under `forms` of the backend
4. Self-hosted form its member states for its environment's `scheduling`, or the sole form of a member that has one

- `forms` of the backend and of an environment, and `on` of a `place` row, are the one statement of a hosted form
- One value under the backend's `forms` moves one category in every environment with machines, and mail in its zone's environment with no `label` alone
- One value under an environment's `forms` moves its category there alone
- `forms` of an environment states only a form that differs from the backend's
- Form values under `on` move one instance: `place(postgres, { on: neon.postgres() })` puts one at its vendor, and `forms` keeps every other
- `place` rows whose `on` names machines hold their instance self-hosted on them, whatever `forms` states for its category
- Categories take their form from these values alone and never from which vendors a definition names elsewhere
- Resolver refuses a second form of one category in one `forms` list, backend or environment, as it resolves `local` or places an environment
- More than one member of one category in `members` is refused alike
- Form values under `on` outside their thing's category are refused at check, naming the row and the form
- Hosted forms ignore `scheduling`, and every self-hosted member has a form for each value of it

Forms stated in one environment and read by every other would give a value a scope its field does not show. Resolving a category to the one vendor a document names let a backup bucket in staging refuse production's `bucket()` with no row of production changed, and Radius resolves a recipe from its environment's own table alone.

### [04.4]-[ENVIRONMENT]

Fields of an environment, each holding what its writer stated:

| [INDEX] | [FIELD]      | [HOLDS]                                                 | [UNSTATED]                                    |
| :-----: | :----------- | :------------------------------------------------------ | :-------------------------------------------- |
|  [01]   | `zone`       | Zone value its routes, directory, and mail answer under | No zone                                       |
|  [02]   | `label`      | Name prefixing each of its names                        | No label                                      |
|  [03]   | `machines`   | Machine values, each whole                              | None                                          |
|  [04]   | `scheduling` | `'machine'` or `'cluster'`                              | Absent from the document, read as `'machine'` |
|  [05]   | `forms`      | Form values that differ from the backend's              | Backend's                                     |
|  [06]   | `members`    | Member values                                           | Catalog defaults                              |
|  [07]   | `backup`     | Bucket value of a store                                 | None                                          |
|  [08]   | `instances`  | Instance values                                         | Derived                                       |
|  [09]   | `apps`       | App identities, at least one                            | Every app of the backend                      |
|  [10]   | `place`      | `place` rows                                            | Derived and recorded                          |
|  [11]   | `routes`     | `route` rows                                            | Derived                                       |
|  [12]   | `settings`   | `set` rows, one per app                                 | Each app's own                                |
|  [13]   | `containers` | Container values                                        | None                                          |
|  [14]   | `daemons`    | Daemon values                                           | None                                          |
|  [15]   | `oncall`     | Destination values                                      | Repository's issues                           |
|  [16]   | `window`     | `weekdays`, and whole UTC hours `start` and `end`       | Derived and recorded                          |

- `machines` holds each machine value whole, its one home, and `on` of a `place` row and every other field naming a machine holds its identity
- Machines sit in one environment each, so no code collects machine values across fields
- `apps` is a list of at least one, and an empty list is refused at its path, since an empty list equals one left out and would mean every app
- Every app of a backend runs in every environment unless `apps` narrows it
- Entries of `apps` naming no app of the backend are refused at check
- `window` holds at least one weekday, and whole hours `start` and `end` from 0 to 23 that differ, `end` excluded, and any other is refused at its path

### [04.5]-[SCHEDULING]

`scheduling` is one field of an environment, `'machine'` or `'cluster'`:
- `'machine'`: each machine runs Docker Engine, and the engine places each thing on a machine with no scheduler
- `'cluster'`: the environment's machines are the nodes of one K3s cluster, and a scheduler places, restarts, and replaces containers
- Machines take their baseline from it: Docker Engine under `'machine'`, K3s under `'cluster'`
- It is stated once per environment, never per machine, instance, or app, and separate environments can differ
- App rows are identical under both values, and hosted forms ignore it
- `local` is `'machine'` on this computer, with its daemon and endpoint derived from that computer's operating system
- Changes of its value are moves the plan derives, holding both container ranges of the environment while they run
- `machine` names a kind and a value of `scheduling`, the one double use of a word

Schema holds `'cluster'` from the first build, since adding a cluster to a model shaped without one is a refactor, and building its driver later is not.

### [04.6]-[PROCESSES]

Process rows of an app hold `entry`, `port`, `once`, `gpus`, `memory`, `cpus`, and `keep` of `ready` and `stop` alone:
- `entry` is an argument list whose first word is a file of app code or a program of its image
- `once` makes a task that runs to completion at a release, in place of a process that runs continuously
- Processes restart whenever they exit under every `scheduling`, since workload controllers force `restartPolicy: Always`
- `keep` of a process for that reason takes no `start`, `restart`, or `attempts`
- Containers and daemons take the whole `keep`
- Instances take no `keep`, and their member holds how they are kept, since a field a hosted form refuses would be deleted at a move to a vendor

### [04.7]-[VENDOR_MODULES]

Each vendor a consumer uses is one module `zirbana/<vendor>`, and its values are the one way a definition names that vendor:

| [INDEX] | [MODULE]               | [BUILDERS]   | [ROLE]                                            |
| :-----: | :--------------------- | :----------- | :------------------------------------------------ |
|  [01]   | `zirbana/digitalocean` | `server`     | Machine vendor, the one sketches and fixtures use |
|  [02]   | `zirbana/aws`          | `server`     | Machine vendor                                    |
|  [03]   | `zirbana/azure`        | `server`     | Machine vendor                                    |
|  [04]   | `zirbana/google`       | `server`     | Machine vendor                                    |
|  [05]   | `zirbana/incus`        | `server`     | Machine vendor                                    |
|  [06]   | `zirbana/cloudflare`   | `zone`, `r2` | DNS zone, object storage form, and bucket         |
|  [07]   | `zirbana/backblaze`    | `b2`         | Backup bucket                                     |
|  [08]   | `zirbana/doppler`      | `project`    | Hosted secret store                               |
|  [09]   | `zirbana/tailscale`    | `tailnet`    | Private network                                   |
|  [10]   | `zirbana`              | `ssh`        | Owned machine, which is no vendor                 |

Known names of a vendor:
- Fields taking a known name or any text are their words or text: `'a' | (string & {})`, `Literal['a'] | str`, and C# `string`
- `| string` alone widens a union to `string` and loses every completion, which the intersection keeps
- Values are held as written and refused by their vendor alone, at planning
- Each vendor's known names are data of its file in `providers`, read from that vendor's own list, since resolving reads no network
- DigitalOcean's regions are those `GET /v2/regions` lists as open, and its sizes those of its size list

`<vendor>.server({ size, region })` is each machine vendor's one builder:
- `size` is required and `region` optional, each a known name, since a vendor requires a plan and can compute a location
- DigitalOcean maps them to `size` and `region` of `digitalocean_droplet`, with `zirbana.<backend>.<environment>.<machine>` as `name`
- That name is a hostname of four labels, and every other machine vendor maps `size` and `region` to its own machine resource alike
- `<vendor>.server` takes no other field, since a product's words differ from a vendor's and a machine's baseline is the product's

DigitalOcean leads every plain-machine signal a team leaves behind, and its facts hold for every Droplet:
- It bills per second, and creates and destroys a Droplet with no person
- Droplets of 2 vCPU and 4 GiB cost $24 a month, and an account holds 3 Droplets of at most $48 a month until $50 is prepaid
- Ports 25, 465, and 587 are blocked, so mail leaves through its vendor's HTTPS API
- No size is arm64, and a stopped Droplet is billed in full
- Any change of `user_data` replaces the Droplet, so its first-boot fields sit under `ignore_changes`

Other vendor values:
- `ssh({ host, user })` sits in module `zirbana` with tag `ssh`: `host` is an IP address or a host name by the domain label rule
- `user` of `ssh` is optional, `root` where absent, and `ssh` takes no other field
- Hostinger holds no module: a Hostinger machine is an owned machine, `ssh({ host, user })`, bought, renewed, and ended in Hostinger's panel
- Hostinger's API holds no delete and each create is a prepaid purchase, and its provider v0.1.23 destroys through a removed route
- That provider attaches a key and installs none, so a machine it creates holds no host key of the engine's at its purchase
- Zone values hold their identity as `id`, `zone:<domain>`, which `cloudflare.zone` takes by position and a route names, typed `ZoneId` in `types`
- Cloudflare zones and buckets belong to the one account their token reaches, read through `cloudflare_accounts` at planning
- Tokens reaching more than one Cloudflare account are refused, listing each, since the provider needs an account id and no writer names one
- `backblaze.b2(bucket)` and `cloudflare.r2(bucket)` take a bucket by position, which `backup` requires and `forms` refuses
- Buckets the engine makes for stored state or backup are private and take no field, and a share's bucket takes its request's fields
- Region of a B2 bucket is the one its key's account fixes
- `doppler.project()` takes nothing: its project is named for the backend, the name Doppler's API reads it by
- That project is made by a person before a first apply, since it holds every credential, and the engine reads it and never creates it
- Each environment reads the config of its own name in that project
- Doppler's answer at planning is the one check of that name, since Doppler publishes no grammar and no length for a project's name

### [04.8]-[VENDOR_TRIALS]

Vendor modules are tried in layers, each with no account until the last:
1. Its Terraform JSON snapshot is checked by `tofu validate` with that vendor's real provider
2. Each first-boot rule is checked by `tofu plan -refresh=false` over a written state with a fake credential, offline once providers are cached
3. Incus system containers from `images:debian/13/cloud` with `openssh-server` added stand for the machine in every live case
4. AWS's emulator serves the AWS module's create, read-back, drift, correction, delete, and lock
5. Live cases at a vendor run on a schedule once an account exists there, DigitalOcean's first

- Incus system container boots the engine's cloud-config byte for byte as a vendor receives it, on any Apple silicon Mac and a hosted Linux runner
- Incus VMs, or a `tun` device handed to the container, serve a kernel `tailscaled`
- System containers prove no vendor's metadata service or public address, and no stand-in serves a plain-machine vendor's API

## [05]-[APPS]

Every app reads what its declaration requested, connection values of each `needs` key and its settings, as environment variables typed by one file the engine writes in the app's own language. No project commits that file, and nothing of this product enters production for it.

### [05.1]-[SETTINGS_AND_SECRETS]

- Apps declare each setting they read: `setting(<default>)` for a plain value, and `secret()` for a value never written in code
- Setting values are text reaching a process as one environment variable, so `setting` requires its default and a bare app is valid everywhere
- Environments override a plain setting by `set(app, values)`, printed `{ "app": "app:<name>", "values": {...} }`, text by setting key
- Check refuses a `set` row naming a key its app lacks or a `secret()` key, and a second row for one app in one environment
- Secret values sit in the secret store, and a plan refuses a missing secret by name
- `secret()` whose variable is the root key's or an owned machine's key's fails at check, naming both
- Under `local`, a `secret()` takes its value from `ZIRBANA_<SETTING>` of the environment that runs `up` or `exec`
- `local` holds no account and so no secret store: a person passes a secret through `op run` or an export, and no file holds it
- Secrets missing under `local` are refused by their variable before any part starts

### [05.2]-[VARIABLES]

- Connection values reach a process as `ZIRBANA_<KEY>_<PROPERTY>`, one per property of the key's category, and settings as `ZIRBANA_<SETTING>`
- Every name holds the one prefix `ZIRBANA_`, which keeps it clear of `PATH`, `HOME`, and an app's own variables
- Keys and setting names are written in upper case with an underscore at each word boundary (`logLevel` as `LOG_LEVEL`, `ZIRBANA_DB_POOL_URL`)
- One variable per property, since one variable cannot hold a bucket and its key
- Names join words with single underscores and hold no `__`, since .NET configuration binds a section only at `__`
- .NET configuration reads each name as one flat key (`builder.Configuration["ZIRBANA_DB_URL"]`), and C# app code reads values through its file
- `needs` keys and settings share one namespace: check refuses distinct names yielding one variable, one key in both, and keys equal but for case
- Any language reads the variables with no library, and the app's file types them
- OpenTelemetry's own variables reach every process beside them under their standard names, which no SDK reads under a prefix

Each output of a part has one value per consumer, and only its address differs, since no one address serves a host process and a container on a Mac:
- Host processes receive `127.0.0.1` and the part's published port in `HOST`, `PORT`, and every URL
- Declared containers of `local` map outputs to the names their image reads through their `env`, with the part's alias and container port
- Fixtures return their values to test code and set no variable
- `USER`, `PASSWORD`, `DATABASE`, `BUCKET`, `PREFIX`, `NAME`, and every other value are equal for every consumer

### [05.3]-[CONNECTION_VALUES]

Each category has one list of properties that every member of it emits, ending in `TLS`:

| [INDEX] | [REQUEST]                | [PROPERTIES]                                                                                             |
| :-----: | :----------------------- | :------------------------------------------------------------------------------------------------------- |
|  [01]   | `postgres`               | `HOST`, `PORT`, `USER`, `PASSWORD`, `DATABASE`, `URL`, `POOL_URL`, `READ_URL`, `TLS`                     |
|  [02]   | `clickhouse`             | `HOST`, `PORT`, `USER`, `PASSWORD`, `DATABASE`, `ENDPOINT`, `TLS`                                        |
|  [03]   | `cache`, `kv`            | `HOST`, `PORT`, `USER`, `PASSWORD`, `PREFIX`, `URL`, `TLS`                                               |
|  [04]   | `bucket`                 | `ENDPOINT`, `REGION`, `BUCKET`, `ACCESS_KEY_ID`, `SECRET_ACCESS_KEY`, `TLS`, `PUBLIC_URL` if public      |
|  [05]   | `queue`, `receive`       | `STORE`, `URL`, `NAME`, `TLS`                                                                            |
|  [06]   | `stream`                 | `STORE`, `URL`, `NAME`, `APP`, `TLS`                                                                     |
|  [07]   | `mail`                   | `STORE`, `URL`, `NAME`, `FROM`, `TLS`                                                                    |
|  [08]   | `identity`               | `ISSUER`, `DISCOVERY_URL`, `JWKS_URL`, `AUDIENCE`, `TLS`                                                 |
|  [09]   | `identity({ callback })` | As `identity`, adding `CLIENT_ID`, `CLIENT_SECRET`, `CALLBACK`, `SCOPES`, a `files` app taking no secret |
|  [10]   | Another app's process    | `HOST`, `PORT`, and no `URL`                                                                             |

Rules of each value:
- Each client constructor takes those parts, and an S3 client takes an endpoint and keys and no URL
- `TLS` is `true` or `false`, and every URL names its TLS mode, so a hosted form that requires TLS changes no app code
- URLs of a database are `postgresql://<user>:<password>@<host>:<port>/<database>?sslmode=<mode>`, `POOL_URL` at the pooler's port
- `pg`, Postgres.js, psycopg, asyncpg, `sqlx`, and `tokio-postgres` each read `postgresql://`
- `READ_URL` connects from the first day as a role with `default_transaction_read_only = on`, so a write through it fails in tests
- `READ_URL` equals `URL` in host until a standby exists, so adding one changes no app code
- Plans adding a standby name each app holding `READ_URL` and state that its reads can now lag, since a read of its own write then breaks
- `URL` of a cache and of a `kv()` is `redis://<user>:<password>@<host>:<port>`, `rediss://` where `TLS` is `true`
- `redis`, `ioredis`, redis-py, valkey-py, and Rust's `redis` read `redis://`, and `ioredis` and redis-py refuse `valkey://`
- `PREFIX` is the share's key prefix, `<spelling>:`
- `ENDPOINT` is `http://<host>:<port>`, or `https://` where `TLS` is `true`
- `REGION` is `us-east-1` on a self-hosted member, which ignores the region every SDK requires
- `STORE` of a queue and a stream is the member word its request resolved to, `postgres` for both
- Queue's `URL` names its home for its receiver and for a sender holding no PostgreSQL request
- Any other sender's queue `URL` names its first PostgreSQL request by key
- `URL` of a stream names the stream's database, and `APP` is the reading app's name
- No engine runs beside a sender in production to trim a stream for it, and a worker reads only what its link states
- Npgsql refuses a `postgresql://` URL and neither C# client of Valkey reads `redis://`, so C#'s file builds each one's own string
- ClickHouse values reach its HTTP interface, which every official client of the four languages speaks, and no app reaches its native port
- Analytical database's `ENDPOINT` is `http://<host>:<port>`, or `https://` where `TLS` is `true`, and holds no credential
- No ClickHouse `URL` holds credentials, since the Rust client sends a user from `with_user` alone and reads none inside its URL
- Python's ClickHouse client takes TLS from `secure` or the port, never from a scheme
- `PORT` of a self-hosted ClickHouse is its HTTP port 8123, published at a drawn loopback port under `up` and `exec`, and ClickHouse Cloud's is 8443
- C#'s file gives ClickHouse's `ConnectionString` in ClickHouse.Driver's keywords: `Host`, `Port`, `Protocol`, `Username`, `Password`, `Database`
- `Protocol` is `https` where `TLS` is `true`, else `http`
- TypeScript app code passes `endpoint` as `url` of `createClient` and never spreads the record, since `host` is that client's deprecated URL name

### [05.4]-[APP_FILE]

Each command that starts from the definition writes, for each app, one file in its base's language into a folder of the app holding a `.gitignore` of `*`: `zirbana`, or `backend` for `rust`. Git ignores the folder with no rule of the consumer's. The engine writes the `.gitignore` and the file only where their bytes differ, each through a temporary file renamed into place, and writes none for an app whose folder or project file is absent or whose source is `files` or `image`.

Place and lifetime:
- One writer per language serves a definition of any language, written from the document alone, and no builder holds a type parameter
- Apps in a language other than their definition's read the same file, which needs no value of the declaration's language
- Nothing app code reads is committed, and the plan's stale check guards the workflow file alone
- Clones fail to check until their first command, and a file is stale from an edit of its declaration until the next command
- Engine adds each app's file to that app's image build, since a file Git ignores reaches an image only where the engine adds it
- No build runs the definition and no build step runs Python app source: the engine holds the document when it writes each Dockerfile
- Engine writes no `.gitattributes` into a consuming repository
- Two apps whose bases name one folder are refused at check, naming the folder, since both would write one file
- Each file's header comment marks it generated: "Generated by zirbana from the declaration of app `<app>` at each command..."
- Each command writing app files records its definition root as `roots/<12 hex digits of the SHA-256 of its canonical path>` of the user's engine folder, holding that path
- Entry is written through a temporary file renamed into place, only where its bytes differ, so each worktree holds an entry of its own

Contents in every language:
- One record per category its app requests, one `Resources` with a field per `needs` key and setting, `resources()`, and `fixtures`
- `fixtures` holds each key's request in its document form, which a fixture starts, its `structure` folder joined to its app's folder as a path from the definition root
- Check refuses a `structure` folder whose join to its app's folder leaves the definition root, under the folder rule
- Records hold typed values alone, and the file imports no package of this product or of a store's client
- Files naming a client fail their compiler in an app without that client, so app code builds each client it chooses from the values
- App code owns each client it builds and closes it, in every language
- Names the declaration lacks, another app's or a misspelling, are refused at their access by each language's compiler or checker
- `PORT` is a whole number from 1 to 65535, `TLS` a boolean of `true` or `false`, `STORE` its member's word, every other value text

Reading:
- `resources()` reads every variable of its app at its call, since a read at import fails a test file that never calls it
- Processes started without their values stop at their first line that reads them
- `resources()` fails once, naming every variable missing or malformed, so a person sets them in one pass
- Its message reads ``app <app> cannot read its resources: <fault>, ...: start it with `zirbana exec <app> -- <command>` ``
- Faults read `<VARIABLE> is not set`, or `<VARIABLE> holds "<value>", not <form>`, naming the port range, `true or false`, or the word
- `STORE` holding another member's word is refused by name

Fields fixed by the file:
- Bucket records hold path-style addressing as a literal of the file, in the form its language's S3 client reads
- At a host name, a container's alias among them, the S3 clients of TypeScript, C#, and Rust address `<bucket>.<host>`
- SeaweedFS answers a request at `<bucket>.<host>` with an empty listing or `NoSuchBucket`, and boto3 addresses by path at any custom endpoint
- TypeScript's bucket record holds `requestChecksumCalculation: "WHEN_REQUIRED"`, which app code passes beside the address fields
- TypeScript SDK's default presigned `PutObject` holds a CRC32 over no body, which SeaweedFS answers with `BadDigest`
- Engine sets no unprefixed `AWS_` variable in place of those fields
- Cache key prefixes are the field `prefix` of their record in their language's spelling, and the file holds no function applying them
- App code passes `prefix` to a client that takes one (`keyPrefix` of `redis` and `ioredis`) or writes it before each key
- No Python client applies a prefix to commands, and a function applying one calls a client
- Queue and stream records type `store` as their member's word, and each writer's output passes the record to that language's worker binding

Secrets:
- Records printed or logged through their language's default text form show no password, URL, key, or secret
- App code reads each hidden value as the plain text it is, and no wrapper type stands between
- Hidden values are `PASSWORD`, `URL`, `POOL_URL`, `READ_URL`, `SECRET_ACCESS_KEY`, `CLIENT_SECRET`, and each `secret()` setting
- Reads, spreads, `structuredClone`, and worker messages give plain text in TypeScript

Keys of `needs` or `settings` are an ASCII letter, then ASCII letters and digits. Check refuses, for every app in any language, a key any language's file reserves in the spelling it gives the key, so no file marks, renames, writes raw, or refuses a key of its own:

| [INDEX] | [KEY_SPELLED]                                                  | [RESERVED_BY]                                                          |
| :-----: | :------------------------------------------------------------- | :--------------------------------------------------------------------- |
|  [01]   | `toJSON`                                                       | TypeScript: a record's own `toJSON` shadows the one hiding secrets     |
|  [02]   | Snake case a keyword of Python 3.15 (`keyword.kwlist`)         | Python                                                                 |
|  [03]   | Snake case a strict or reserved keyword of Rust's 2024 edition | Rust                                                                   |
|  [04]   | Snake case `str` or `field`                                    | Python: a field of `Resources` shadows it for each field after it      |
|  [05]   | Upper camel case a member or record C#'s `Resources` declares  | C#: `Load`, `Fixtures`, `PrintMembers`, `ToString`, `<Record>Values`   |

### [05.5]-[LANGUAGES]

| [INDEX] | [BASE]   | [FILE]                                        | [APP_CODE_READS]                                     |
| :-----: | :------- | :-------------------------------------------- | :--------------------------------------------------- |
|  [01]   | `node`   | `<rootDir>/zirbana/resources.ts`              | `import { resources } from './zirbana/resources.ts'` |
|  [02]   | `python` | `<package>/zirbana/__init__.py`               | `from <package>.zirbana import resources`            |
|  [03]   | `dotnet` | `zirbana/Zirbana.g.cs` beside the `.csproj`   | `Resources.Load()`, with no `using`                  |
|  [04]   | `rust`   | `backend/mod.rs` beside the crate's root file | `#[rustfmt::skip] mod backend;`                      |

Names each file gives, shown for a database request under key `db`:

| [INDEX] | [LANGUAGE] | [RECORD]                             | [FIELD]    | [KEY_FIELD]  | [FIXTURE]      |
| :-----: | :--------- | :----------------------------------- | :--------- | :----------- | :------------- |
|  [01]   | TypeScript | `interface RelationalDatabase`       | `poolUrl`  | Key as named | `fixtures.db`  |
|  [02]   | Python     | `class RelationalDatabase`           | `pool_url` | Snake case   | `fixtures.db`  |
|  [03]   | C#         | `Resources.RelationalDatabaseValues` | `PoolUrl`  | Upper camel  | `Fixtures.Db`  |
|  [04]   | Rust       | `struct RelationalDatabase`          | `pool_url` | Snake case   | `fixtures::DB` |

TypeScript:
- `rootDir` is what each `tsconfig*.json` of the app folder holding the app's sources by `include` or `files` states through `extends`
- `${configDir}` reads as the app folder, and the file sits in the deepest root inside it, at `<app>/zirbana/resources.ts` where none states one
- Files inside `rootDir` are emitted to `outDir` with the app's code, where one beside `src` fails TS6059
- Configs whose root does not hold the file's folder are refused, naming that config
- `extends` naming a package resolves as `tsc` resolves it, up each ancestor's `node_modules`
- Packages holding `exports` resolve through it alone: subpath keys, `*` patterns, arrays, and conditions `node`, `require`, `types`, `default`
- Packages without `exports` resolve to `<spec>.json`, then their `tsconfig` field, then `<spec>/tsconfig.json`
- Chains extending themselves, and paths rising above the tree's root, are refused at their config
- Configs that are no JSON with comments holding an object of compiler options are refused at their path
- Each record is an `interface` with every field `readonly`, named as a client's option names that value (`accessKeyId`, `forcePathStyle`)
- `Resources` keeps each key's and setting's spelling, and `fixtures` is an object `as const`
- App code passes a record's fields to a client's constructor, a bucket's as its address fields with `credentials: files`
- Spreads of a record into a client copy its secret key into the client's own config, and check no excess property
- `resources.ts` reads variables through `globalThis` cast to `{ process: { env: Record<string, string | undefined> } }`
- TypeScript 7 gives `process` no type without `@types/node`, and the cast compiles beside `@types/node`
- `resources.ts` imports nothing, and passes `tsc` under `strict`, `exactOptionalPropertyTypes`, `isolatedDeclarations`, and `types: []`
- `resources()` throws an `Error` holding the message
- One helper `sealed` builds each record holding a hidden value, `Resources` included, making each hidden field an enumerable getter
- `sealed` sets a prototype whose `toJSON`, non-enumerable so `for...in` lists no key of it, writes `<hidden>` for each getter
- That form hides each secret from every printing form on Node, Bun, and Deno

Python, where `<package>` is the package the `[build-system]` backend builds, the first holding an `__init__.py`, else the last tried:

| [INDEX] | [BACKEND]                    | [PACKAGE]                                                                                               |
| :-----: | :--------------------------- | :------------------------------------------------------------------------------------------------------ |
|  [01]   | `hatchling.build`            | First of `packages` of the wheel target or `[tool.hatch.build]`, else `<name>`, then `src/<name>`       |
|  [02]   | `maturin`                    | First part of `[tool.maturin]` `module-name`, else `[project].name` with `-` as `_`, in `python-source` |
|  [03]   | `uv_build`, another, or none | `module-name` of `[tool.uv.build-backend]`, else `[project].name` spelled, under `module-root`          |

- Hatchling's `<name>` is `[project].name` as hatchling spells it, and `uv_build` spells it in lower case with each run of `-`, `_`, `.` one `_`
- `module-root` is `src` unless stated, else the app's root, and an app with no package takes the same name
- App code imports the file absolutely, since a relative import runs only inside a package
- Records are `@dataclass(frozen=True, slots=True, kw_only=True)` over the standard library alone, `Resources` among them
- `TypedDict` gives no attribute access as `r.uploads` draws, and Pyright refuses every `frozendict(...)` call that `ty` passes
- `resources()` reads `os.environ` and raises `LookupError` holding the message
- Each hidden field is marked `field(repr=False)`
- `fixtures` is a frozen dataclass of one `Fixture[R]` per key: `request`, the request's document form as text, and `record`, its record class `R`
- `Fixture[R]` makes a fixture yield the app's own class in `ty`, Pyright, and basedpyright
- `frozendict` gives `fixtures.<key>` no attribute access
- `zirbana/__init__.py` passes Pyright in strict mode and `ty` with `respect-ignore-files = false`, since `ty` skips a folder its `.gitignore` names
- `pytest11` plugin of the development package writes the file at `pytest_configure` in the controller alone, never where `config.workerinput` exists
- Under `pytest -n`, `pytest_configure` runs in the controller and again in each worker, so a write outside the controller races

C#:
- `Zirbana.g.cs` sits in the folder of the project file the `dotnet` source names, which the SDK's default compile glob takes in
- .NET SDK excludes `**/.*/**`, and a file above the project's folder fails CS0103
- Projects other than `.csproj` take no file
- `Zirbana.g.cs` opens `// <auto-generated/>`, `#nullable enable`, and `global using global::<Namespace>;`, then declares `namespace <Namespace>;`
- `// <auto-generated/>` marks it generated for Roslyn and CA1515 skips it, and `#nullable enable` keeps nullable checking on
- Top-level programs need a `using` to read a namespace, which the file's own `global using` gives
- `<Namespace>` is the project file's name less its extension as `dotnet new` spells it, each segment a verbatim identifier (`my-api` as `@my_api`, `A..B` as `@A.@_.@B`)
- `RootNamespace` of the SDK replaces spaces alone, and a test project `dotnet new` makes beside the app nests in `dotnet new`'s spelling
- Types are `public sealed record` in that namespace, so app code names them with no `using`
- Tests in `namespace <Namespace>.Tests;` read `Fixtures` with no `using`, a static class of one `(string Request, string Variable)` per key
- Test projects referencing more than one app fail CS0433 on global-namespace types and CS0122 on `internal` ones, and need no `InternalsVisibleTo` here
- `Zirbana.g.cs` compiles over `Microsoft.NETCore.App` alone, which holds `IConfiguration`, and an app with no workers references nothing of this product
- Publish output holds the app alone
- `Resources.Load()` reads the process environment, and `Resources.Load(IConfiguration)` any configuration source
- `UseSetting` of a test's host reaches `builder.Configuration` before `Program.cs` reads it, and parallel tests share one process environment
- `Resources.Load` throws `InvalidOperationException` holding the message
- Database records give `ConnectionString`, `PoolConnectionString`, and `ReadConnectionString` in the keyword form Npgsql reads
- Each is built through `System.Data.Common.DbConnectionStringBuilder`: `Host`, `Port`, `Username`, `Password`, `Database`, `SSL Mode`, `Options`
- `SSL Mode` is `VerifyFull` where `TLS` is `true`, else `Disable`, and `Options` is the URL's `options`
- `PoolConnectionString` ends `;No Reset On Close=true`
- Analytical database's record gives `ConnectionString` in ClickHouse.Driver's keyword form, through `System.Data.Common.DbConnectionStringBuilder`
- Queue, stream, and mail records give `ConnectionString` and convert implicitly to `(string Store, string Url, string Name)`
- Worker binding takes that tuple, so it names no type of the app's file
- Cache and `kv()` records give `Configuration`, `<host>:<port>,user=<user>,password=<password>,ssl=<tls>`
- GLIDE and StackExchange.Redis both read `Configuration`
- Bucket records give `ForcePathStyle` of `true`
- Each record holding a hidden value, and `Resources` holding a secret, gets `private bool PrintMembers(StringBuilder)` writing its other members
- Generated `ToString` of a record prints every member until `PrintMembers` replaces it

Rust:
- Binary roots of an app declare `#[rustfmt::skip] mod backend;`, and an app with a library declares `#[rustfmt::skip] pub mod backend;` in its root
- `backend/mod.rs` sits beside that root file, so a library's integration tests reach it
- Engine finds the root by `cargo metadata`: the library, else the binary `bin` of its source or `default-run` names, else its one binary
- Packages with no library and no such binary are refused, naming `bin`
- No `build.rs` or build crate exists for the file: Cargo and rust-analyzer read the module as source, and Cargo recompiles it once rewritten
- Files marked `@generated` are formatted by rustfmt, and a stable toolchain refuses `#![rustfmt::skip]` and `format_generated_files`
- `backend/mod.rs` opens `#![allow(dead_code, reason = "an app reads the part of its requests it uses")]` and documents every item
- Builds under `-D warnings` fail an unread function, `clippy::allow_attributes_without_reason` refuses an `allow` with no `reason`
- `missing_docs` refuses an undocumented item of `pub mod backend;`
- `backend/mod.rs` uses `std` alone and converts into no client crate's type, since `sqlx`, `redis`, `aws-sdk-s3`, and `object_store` take text or fields
- `port` is `NonZero<u16>`, since `str::parse::<NonZero<u16>>` refuses 0 and any value past 65535, and a leading `0` or `+` is refused
- `store` is a unit struct per member word (`Postgres`), displaying the word
- `pub fn resources() -> Result<Resources, Unset>`, where `Unset` names each variable missing, malformed, or not UTF-8, since `VarError` names none
- `Unset` implements `Error`, and its `Debug` prints its sentence, which a `main` returning it prints
- Each record holds an associated function `read`, building it from any lookup of a property's name (`POOL_URL`) to its value
- `resources()` calls each record's reading over `std::env::var`
- Each record holding a hidden value, and `Resources` holding a secret, writes its `Debug` by hand, ending in `finish_non_exhaustive()`
- Fields a hand-written `Debug` reads are no dead code
- `fixtures` is a module of one `pub const <KEY>: Fixture<R>` per key, `R` being the key's record
- `backend` is the module's name, so `zirbana` names the development crate of fixtures, since a module `zirbana` at a crate root hides that crate
- Apps whose library target, one of their dependencies, or a module of their crate root is named `backend` are refused before the file is written, naming it
- `mod backend;` shadows a library named `backend` (E0432) and meets an app's own `src/backend.rs` (E0761)
- Dependencies renamed to `backend`, and `-` read as `_`, are refused alike, and a `backend` folder the engine wrote is no module of the app's

### [05.6]-[WRITERS]

- Each writer of an app's file takes an app of the decoded document, selected at dispatch by its source's base
- `given` of `document` yields each `needs` key's category, member word, widening, variable name, and properties with their names
- It yields each key's request too, its `structure` folder joined to its app's folder
- Each widening of `catalog` adds properties to its category's list, as `identity({ callback })` adds a sign-in client's
- That client is OAuth's public client, holding no secret, in a `files` app, and its confidential client in any other
- Record types are named by category and widening, so `identity()` and `identity({ callback })` are `Identity` and `IdentityConfidentialClient`
- Client record of a `files` app is `IdentityPublicClient`
- Settings reach each writer as their app states them, each variable from `variable` of `document`
- `document` computes every variable name once, the same name its check forms, and the binary, `xtask`, and `tests` pass each writer the decoded app alone
- No writer reads a resolved value, since one file serves its app in every environment and under every `scheduling` value
- Each category's share sits on one member, which the record names
- `codegen` names `document` for the app and its records, and `types` and `catalog`, whose `Category`, `Member`, `Property`, and `Widening` it branches on, and its builders read the description alone

## [06]-[CATALOG]

Every category holds members this product integrates, each a choice a consumer can set, and one member is the default a bare request takes. Anything outside the catalog is a container or a composed part.

### [06.1]-[CATEGORIES]

Categories divide by who asks for them: an app requests a share of some, and an environment or the backend holds the others for every app:

| [INDEX] | [CATEGORY]            | [ASKED_BY]  | [DEFAULT]                 | [OTHER_MEMBERS] | [SHARE]                     | [RUNS_AS]         |
| :-----: | :-------------------- | :---------- | :------------------------ | :-------------- | :-------------------------- | :---------------- |
|  [01]   | Relational database   | App         | PostgreSQL                | None            | Database and roles          | Server or vendor  |
|  [02]   | Embedded database     | App         | SQLite                    | None            | File on a volume            | Library in app    |
|  [03]   | Embedded analytics    | App         | DuckDB                    | None            | File on a volume            | Library in app    |
|  [04]   | Analytical database   | App         | ClickHouse                | None            | Database and user           | Server            |
|  [05]   | Object storage        | App         | SeaweedFS                 | RustFS          | Bucket and key              | Server or vendor  |
|  [06]   | Cache                 | App         | Valkey                    | None            | Key prefix                  | Server or vendor  |
|  [07]   | Key-value store       | App         | Valkey                    | None            | Server per request          | Server            |
|  [08]   | Queue                 | App         | PostgreSQL                | None            | Queue                       | Share of a server |
|  [09]   | Stream                | App         | PostgreSQL                | None            | Stream                      | Share of a server |
|  [10]   | Identity              | App         | Zitadel                   | None            | Project and clients per app | Server            |
|  [11]   | Mail                  | App         | Mailpit, which captures   | Stalwart        | Send queue and address      | Server or vendor  |
|  [12]   | Reverse proxy and TLS | Environment | Traefik                   | Nginx           | Route per app               | Server or vendor  |
|  [13]   | Telemetry             | Environment | Victoria store per signal | None            | Endpoint per machine        | Server or vendor  |
|  [14]   | Backup                | Environment | Object storage            | None            | Path per instance           | Vendor or machine |
|  [15]   | Secrets               | Backend     | Secret store              | None            | Named values                | Vendor            |
|  [16]   | DNS                   | Environment | Zone                      | None            | Records per route           | Vendor            |
|  [17]   | Edge                  | Environment | Records per machine       | None            | Host per route              | Records or vendor |

Products that raise a category question sit as follows:
- PostgreSQL is its category's sole member, and a document store is a category of its own, empty until an app requests one
- Kept key-value data is a category apart from cache, since one Valkey server holds one eviction policy and one memory limit
- Search is no category: the PostgreSQL image holds pg_textsearch, which an app creates in its own database for BM25 ranking
- Mail is a private queue its app sends through and the relay submits, so no app holds a mail credential
- DuckDB belongs beside SQLite, never beside PostgreSQL or ClickHouse: it runs inside its host process and serves analytical queries
- ClickHouse is a server for analytical queries an app requests, and stores no telemetry
- Telemetry is VictoriaMetrics, VictoriaLogs, and VictoriaTraces with vmalert its evaluator, reached through each machine's Collector over OTLP
- Backup is no app request: each form of a stateful member states how it backs up, and `backup` of an environment states where
- Domains, DNS, and machines are infrastructure that parts and apps stand on

Defaults follow one rule:
- Every category names its default member, so a bare request is always valid, and no default waits on a measurement
- Each part is complete by default, its version, ports, privileges, backup, and telemetry set by its member
- Defaults are PostgreSQL, SQLite, DuckDB, ClickHouse, Valkey, SeaweedFS, Zitadel, Traefik, and the work schema for a queue and a stream
- Defaults change by one edited line of the catalog, and no app or environment row changes with them
- Consumers select only by naming another member under `members` or another form under `forms`, and a category left unnamed takes its default

### [06.2]-[LEVELS]

Categories, members, and forms each state their own part of one interface, and each level owns what varies with it:

| [INDEX] | [LEVEL]  | [STATES]           | [MEANING]                                                                           |
| :-----: | :------- | :----------------- | :---------------------------------------------------------------------------------- |
|  [01]   | Category | Share kind         | What one app receives: a database and roles, a bucket and a key                     |
|  [02]   | Category | List of properties | Outputs every member of it emits, each an environment variable of an app            |
|  [03]   | Category | Spelling rule      | Character that stands for `.`, length limit, and refused endings of a share's name  |
|  [04]   | Member   | Options            | Fields a consumer can set, each marked by the forms that hold it                    |
|  [05]   | Member   | Image pin          | One typed constant by digest in its member module, which an updater bumps           |
|  [06]   | Member   | Forms              | One per value that selects it: `machine`, `cluster`, or a vendor's form value       |
|  [07]   | Form     | Resources          | Containers, volumes, files, cluster objects, or vendor resources one instance needs |
|  [08]   | Form     | Readiness          | `ready` value, one shape for a part and for a container                             |
|  [09]   | Form     | Share procedure    | Observe, create, and retire inside a running server                                 |
|  [10]   | Form     | Backup and restore | How its data is copied out and brought back                                         |
|  [11]   | Form     | Upgrade            | How a new release is taken, and how stored data is converted                        |

- Each level is data the resolver reads: `interface` of `catalog` gives a category its default member, limit, `.` character, endings, and properties
- `interface` also gives its reach, direct or through its environment's proxy
- `document` holds no list of properties: its variable rule reads each category's list from `catalog`
- Backup, restore, and upgrade belong to a form, never to a member, since a vendor database has no exec and an operator runs its own upgrade
- Forms write backup, restore, and upgrade as code against traits of `types` that drivers implement, and the share procedure takes no trait
- `machine` form of a member is its image in a container with a volume
- First `cluster` form of a member is that image as a StatefulSet with a volume claim, where exec and copy still work, as score-k8s runs them
- Operator forms (CloudNativePG for PostgreSQL) are another form of their member, selected as any form is
- Embedded members (SQLite, DuckDB) have no instance: each states a volume, a path output, and a backup command alone
- Each member states which values of `scheduling` it has a form for, and whether it runs on one machine, many, or both

Each category's list of properties ends in `TLS`, and every member of the category emits the whole list:

| [INDEX] | [CATEGORY]          | [PROPERTIES]                                                                         |
| :-----: | :------------------ | :----------------------------------------------------------------------------------- |
|  [01]   | Relational database | `HOST`, `PORT`, `USER`, `PASSWORD`, `DATABASE`, `URL`, `POOL_URL`, `READ_URL`, `TLS` |
|  [02]   | Analytical database | `HOST`, `PORT`, `USER`, `PASSWORD`, `DATABASE`, `ENDPOINT`, `TLS`                    |
|  [03]   | Object storage      | `ENDPOINT`, `REGION`, `BUCKET`, `ACCESS_KEY_ID`, `SECRET_ACCESS_KEY`, `TLS`          |
|  [04]   | Cache, key-value    | `HOST`, `PORT`, `USER`, `PASSWORD`, `PREFIX`, `URL`, `TLS`                           |
|  [05]   | Queue               | `STORE`, `URL`, `NAME`, `TLS`                                                        |
|  [06]   | Stream              | `STORE`, `URL`, `NAME`, `APP`, `TLS`                                                 |
|  [07]   | Mail                | `STORE`, `URL`, `NAME`, `FROM`, `TLS`                                                |
|  [08]   | Identity            | `ISSUER`, `DISCOVERY_URL`, `JWKS_URL`, `AUDIENCE`, `TLS`                             |

- Identity requests stating a sign-in client add `CLIENT_ID`, `CLIENT_SECRET`, and `CALLBACK`
- Public bucket requests add `PUBLIC_URL`
- `PASSWORD`, `URL`, `POOL_URL`, `READ_URL`, `SECRET_ACCESS_KEY`, and `CLIENT_SECRET` are secrets, and every other property is plain

Members enter a category by one rule, which keeps each default replaceable:
- Each category holds one default and any count of other members, each written once against its category's interface
- Members enter with an open license, a release within the past year, their category's common interface, and a stated backup path
- Members whose repository is archived leave their category
- Consumers add a part the catalog lacks by composing it from containers, its outputs stated as named output kinds, as data
- Composed parts hold none of the upgrade and backup logic of the catalog's own members

### [06.3]-[FORMS]

- Category or slot each form value serves, and its credential, are data of `providers`, each member value's of `catalog`, and `forms` has no default
- Resolver refuses a second form or a second member of one category or slot in one `forms` or `members`, naming that category or slot
- Resolver refuses a form or member whose category neither the backend's vendors nor the catalog serve
- Instances a machine would run whose member holds no machine form of their category are refused at planning, naming the member
- Vendor forms serve one category under that category's interface in place of its member, so any vendor service speaking its protocol fits
- Options of the member that a form lacks are refused at planning, naming the part, the option, the form, and the vendors that hold it
- Self-hosted forms hold every option the product integrates, and a hosted form holds its vendor's service alone, passing no raw provider setting
- Hosted forms ignore `scheduling`
- Hosted forms take `major` of their instance and serve it where their vendor serves that major, refusing another naming the majors it serves

Each hosted form serves one category and holds its contract, or the category has no hosted form and a request of it is refused by name:

| [INDEX] | [CATEGORY]          | [HOSTED_FORM]                | [CONTRACT]                                                              |
| :-----: | :------------------ | :--------------------------- | :---------------------------------------------------------------------- |
|  [01]   | Relational database | `neon.postgres()`            | Neon project per instance, SQL roles, pooler as `POOL_URL`              |
|  [02]   | Cache               | `aiven.cache()`              | Aiven for Valkey, evicting by `allkeys-lru`, persisting nothing         |
|  [03]   | Key-value store     | None                         | Refused by name, with the vendor facts that refuse it                   |
|  [04]   | Queue, stream       | PostgreSQL's form            | Work schema as SQL in its databases                                     |
|  [05]   | Object storage      | `cloudflare.r2()`            | R2 buckets, their options through Cloudflare's API                      |
|  [06]   | Backup bucket       | `backblaze.b2(bucket)` or R2 | B2 holds a `backup` bucket alone                                        |
|  [07]   | Edge                | `cloudflare.tunnel()`        | Tunnel per environment, a connector beside each proxy, a CNAME per host |

### [06.4]-[SHARES]

- Unnamed requests are private to their app, and their owner text is `<app>.<key>` (`portfolio.db`)
- Named requests belong to the backend with their name as owner text, and a second app shares one by passing that same value
- Identity of a shared thing survives in a document that way, and a request takes a name only to be shared, as `queue('uploads')` and `bucket('images')` do
- Shares are identified by their owner text, which is unique since a name holds no `.`, and how a member spells it enters with its form
- Shares are no data: each sits inside a running server, drifts, and holds no label, so a procedure reconciles it by observe, create, and retire
- Shares are made after their server passes its readiness gate
- Removing a stateful row never deletes data, so retiring a share revokes its access and keeps its data
- Deleting a database, bucket, prefix, or queue is a separate stated act, since a drop at retire loses data a removed line held
- Fixture's shares are dropped at the end of its block

Each member retires a share by its own mechanism:

| [INDEX] | [MEMBER]   | [RETIRED_BY]                                        |
| :-----: | :--------- | :-------------------------------------------------- |
|  [01]   | PostgreSQL | `ALTER ROLE … NOLOGIN`                              |
|  [02]   | Valkey     | ACL user set `off`, then `ACL SAVE`                 |
|  [03]   | SeaweedFS  | `UpdateAccessKey` of the record's key to `Inactive` |
|  [04]   | Queue      | Grants revoked                                      |

### [06.5]-[SPELLING]

Inside its member a share's spelling is its owner text in lower case with each `.` written as its category's character, `_` in every category and `-` in a bucket: `portfolio.uploadQueue` is `portfolio_uploadqueue`, and bucket `portfolio-files`. A bucket name holds no `_` and no upper case, and no name or key holds a `_`, so each spelling keeps the length of its owner text, and a limit measured on owner text holds for the spelling.

- Each category's rule, its `.` character, limit, and refused endings, is data of that category in `catalog`, refusing what any member refuses
- Changes of member therefore refuse no share: RustFS 1.0.7 accepts `a-s3alias`, which SeaweedFS 4.55 refuses
- `spelled(owner, category)` of `resolver` is the one function that reads the rule, with no branch per category, and each share carries its spelling
- Spellings their category refuses, a bucket ending `-s3alias`, are `Unhonored` at `Field::Name` of their owner by `By::Spelling`
- Names hold no `--`, so a bucket's `xn--` never arises
- Owner text past its category's limit is `Unhonored` at `Field::Name` by `By::Limit`, naming the limit
- Keys of one app equal but for case are refused at check, naming the app and those keys, since lower case joins their shares

Each limit is its member's own, measured on owner text:

| [INDEX] | [SHARE]                               | [LIMIT] | [REASON]                                                                       |
| :-----: | :------------------------------------ | :-----: | :----------------------------------------------------------------------------- |
|  [01]   | Bucket                                |   63    | Bucket names are 3 to 63 characters                                            |
|  [02]   | Database                              |   57    | Migrator role `<spelling>_owner` fits 63 bytes, where PostgreSQL cuts silently |
|  [03]   | Queue or stream database              |   57    | Own database of a queue or stream keeps a database's limit                     |
|  [04]   | Sender role                           |   63    | Senders holding no PostgreSQL request take a role spelled from their owner     |
|  [05]   | Queue name, cache or key-value prefix |  None   | Queue names are a value of the work schema, which nothing cuts                 |

### [06.6]-[PROCEDURE]

`planned` and `carried` of `drivers::share` are the share procedure, each a `match` over `Procedure`, the members serving a share, that takes the store's record of the instance and calls that member's own `observed` and `created` in `drivers`, with no trait: no crate but `drivers` implements the procedure, and only a driver reaches a server. `planned` observes each share the request wants and each share the record holds, and the planner turns what it observed into steps; `carried` runs the steps in order. A share the server holds and no request wants is retired.

Each member is reached at the loopback port the record holds for each container port `catalog` states:

| [INDEX] | [MEMBER]   | [CLIENT]                         | [REACHED_AT]                                     |
| :-----: | :--------- | :------------------------------- | :----------------------------------------------- |
|  [01]   | PostgreSQL | `sqlx`                           | Server port, and PgBouncer's port for each login |
|  [02]   | Valkey     | `redis`                          | Its port, as user `default`                      |
|  [03]   | SeaweedFS  | `hyper`, presigned by `rusty-s3` | IAM API of its S3 port, signed by its admin key  |

- Each client runs inside the engine, so a database per test starts no process
- IAM calls are one HTTP request each, where `weed shell` starts a process for each call
- Each member looks up every port, admin secret, and share key of the record before its first request to the server
- Every missing port, secret, and key, and every share a member cannot read, is reported together, each naming the instance

Database shares are observed and made again as follows:
- `observed` reads each role's presence and `rolcanlogin` from `pg_roles`
- `observed` logs in through PgBouncer's port to database `postgres` as each role that can, with its record's password
- Role `pg_roles` lacks -> `CREATE ROLE`
- Login refused -> `ALTER ROLE … PASSWORD`, which the plan reports
- Role with no `rolcanlogin` whose share is wanted again -> `ALTER ROLE … LOGIN PASSWORD` with its record's password
- Login that passes -> nothing
- `Grant` is a step of its own after `CreateDatabase`, run connected to that database, since a grant acts in the database it connects to
- `Grant` states whether its database takes a structure folder, which decides the runtime role's grants with no comparison of role names
- `created` carries out each step, so a share the record lacks has its password drawn and then set

Each step answers a fact of PostgreSQL 19.0 and PgBouncer 1.26.1:
- Passwords edited by hand in the record pass `pg_roles` and fail the app at login, so each login is tried
- PgBouncer's `auth_query` checks SCRAM whatever `pg_hba` says, where a login to 5432 inside the container passes any password
- `127.0.0.1/32 trust` line of the image is why port 5432 inside the container proves nothing
- PgBouncer answers a wrong password and a role absent or without `rolcanlogin` alike, with SQLSTATE `08P01`, so `pg_roles` tells them apart
- Each `ALTER ROLE … PASSWORD` writes a new salt, so the engine sets a password on a mismatch alone
- `LOGIN` alone leaves a role whose password the record lost failing until a second run

## [07]-[POSTGRESQL]

### [07.1]-[TOOLS]

PostgreSQL member uses no outside tool where the server does the job. PostgreSQL 19 has no connection pooler, job scheduler, queue, or DDL export, so pgschema, pgBackRest, and PgBouncer enter its image, and a queue and a stream are SQL of the worker's own:

| [INDEX] | [CONCERN]                   | [PRESET]                                                                     | [DONE_BY]          |
| :-----: | :-------------------------- | :--------------------------------------------------------------------------- | :----------------- |
|  [01]   | Version                     | Major 19, held per instance until a writer states `major`                    | Catalog            |
|  [02]   | Image                       | One image per release, built from `postgres:19` with PGDG packages           | This repository    |
|  [03]   | Extensions                  | Installed in the image, preloaded per instance, created per database         | PGDG packages      |
|  [04]   | Transport                   | TCP with SCRAM on a Docker network or the private network, vendor TLS hosted | Server             |
|  [05]   | Pooling                     | Transaction mode, with a direct endpoint beside it                           | PgBouncer          |
|  [06]   | Roles                       | Migrator and runtime role under `structure`, one owning role without         | Server             |
|  [07]   | Tuning                      | Memory settings from the instance's memory budget, as server arguments       | Planner            |
|  [08]   | Backup                      | Continuous WAL archive, daily full backup with verify, point-in-time restore | Image's pgBackRest |
|  [09]   | Queue and stream            | Work schema in each database naming a queue or a stream, with no extension   | Worker's own SQL   |
|  [10]   | Structure                   | Folder of SQL, compared and applied by a one-off container of the image      | Image's pgschema   |
|  [11]   | Upgrade                     | `pg_upgrade --swap --jobs`, with the old major's image kept in the catalog   | Server             |
|  [12]   | Telemetry                   | `pg_stat_statements`, and `auto_explain` logging slow plans                  | Server             |
|  [13]   | Identifiers, checksums, I/O | UUIDv7, data checksums on, asynchronous I/O                                  | Server             |

Pigsty packages PostgreSQL with extensions, pooling, point-in-time recovery, and monitoring preset, and CloudNativePG enables an extension by name from an image catalog, so a member that fixes all of these is an existing product class.

### [07.2]-[SERVER]

Every instance, development parts and fixtures included, starts its server with:
- `shared_preload_libraries = 'pg_stat_statements,auto_explain,pg_textsearch'` from its first start
- Preloads set at the first start, since a preload takes a restart and a database can create `pg_textsearch` later
- `auto_explain.log_min_duration = '1s'`, so a plan slower than one second reaches the log
- Superuser `postgres`, its password generated by the engine and passed as `POSTGRES_PASSWORD`
- Volume mounted at `/var/lib/postgresql`
- `ready` of `{ exec: ['pg_isready', '--host=127.0.0.1', '--port=5432'] }`
- No setting 19.0 already sets, since its defaults hold the wanted I/O, TOAST, JIT, and lock values

Readiness uses `pg_isready` because the image's first-start server listens on a socket alone, and `pg_isready` tells a server in crash recovery from one that accepts, where `{ tcp: 5432 }` does not.

Values of 19.0 the member keeps and writes nowhere:
- `io_min_workers` and `io_max_workers`, which replace the removed `io_workers`
- TOAST compression `lz4`, and JIT off
- `max_locks_per_transaction` 128
- Authentication by SCRAM alone: MD5 warns, and RADIUS is removed

Memory:
- On a machine the planner computes PostgreSQL's memory settings from the instance's memory budget
- Memory budget is the instance's stated memory, else its share of its machine's allocatable memory less every reservation
- Reservations are those placement records: explicit limits, app replicas, telemetry, and the host's services
- Settings take the instance's connection and maintenance bounds into account
- Settings PostgreSQL lists `postmaster` are server arguments the config hash covers, so a change of one plans a recreate inside the environment's window
- Every other setting is written by `ALTER SYSTEM` and applied by `pg_reload_conf()` at the apply, with no restart
- `max_connections` is `LEAST(<memory budget in bytes> / 9531392, 5000)` on every form the engine starts, `local` and a fixture included
- Copies of one instance take one `max_connections`, from the least budget among them, since a standby under its primary's value refuses queries
- Development part and a fixture keep 19.0's own memory settings, since a part here needs no tuning
- Fixed 100 under `local` refused a project of many apps, whose movers alone take 3 connections per database holding work
- Entrypoint reading its cgroup would hide memory settings from the config hash, so the image computes none
- Dividing a machine's memory among its stateful instances alone overcommits it: a 2,048 MiB machine reached 2,304 MiB committed

Connections:
- Containers on one machine reach an instance over TCP with SCRAM on the project's Docker network, as Aspire does
- Unix socket is no default
- Process on another machine reaches it at its private network address, and a hosted form over its vendor's TLS
- Process on this computer reaches it at `127.0.0.1` and a port published on loopback
- `URL` is the direct endpoint, and `POOL_URL` the pooled one through PgBouncer
- Transaction pooling breaks session features (`LISTEN`, session locks), so structure changes use the direct endpoint
- Worker library opens its pool on `POOL_URL`, since the work schema takes transaction locks alone

### [07.3]-[EXTENSIONS]

Extensions act at levels Pigsty keeps apart:
- Install: the member's image holds every extension an instance can use, and no instance installs a list of its own
- Preload: each instance preloads the libraries of its server's start, and a changed preload takes effect at a restart
- Create: each database creates the extensions its request lists, from those the image holds
- Request that lists an extension the image lacks, or a name twice, is refused at decode at that entry's path
- Database keeps every extension it created, and one leaving its request is never dropped

Image holds, beside the server's own contrib extensions:

| [INDEX] | [EXTENSION]     | [PACKAGE]                | [USE]                                                           |
| :-----: | :-------------- | :----------------------- | :-------------------------------------------------------------- |
|  [01]   | `vector`        | PGDG pgvector 0.8.7      | Vector search                                                   |
|  [02]   | `postgis`       | PGDG PostGIS 3.7.0       | With `postgis_raster`, `postgis_sfcgal`, and `postgis_topology` |
|  [03]   | `pg_partman`    | PGDG pg_partman 5.5.1    | Created on request, no worker preloaded, no queue reads it      |
|  [04]   | `pg_textsearch` | PGDG pg_textsearch 1.6.0 | Preloaded, BM25 ranking                                         |

Rules of the list:
- Member's extension list names every extension `pg_available_extension_versions` gives in the built image
- It leaves out `postgis-3`, `postgis_raster-3`, `postgis_sfcgal-3`, and `postgis_topology-3`, which no database creates
- Live test compares the list with the built image and fails on a difference, since `xtask` runs no Docker
- List written by hand refused names the image holds and passed others it lacks
- List is an enum of the member's module, beside its pin, whose words a request decodes

Search:
- `postgres({ extensions: ['pg_textsearch'] })` gives BM25 search, and search takes no category of its own
- PostgreSQL 19's own ranking uses no global statistics, and pg_textsearch's index stays transactional with the rows it covers
- PGDG builds pg_textsearch 1.6.0 for 19 on both architectures under the PostgreSQL License
- Valkey's search bundle grows its image from 199 to 524 MB and runs no forkless save

Extensions refused by name, since no image holds them:
- TimescaleDB and ParadeDB `pg_search`, which do not install on 19
- Extension pg_cron, which PGDG builds for 19 and nothing needs: slots of the work schema replace a scheduler, and the mover runs retention
- Extension pgmq, which no queue uses

pg_cron's launcher would block no fixture template's copy, since pg_cron 1.6.8 blocks a copy only of `cron.database_name` or of a running job's database. pg_partman stays at 5.5.1, since the 5.5.0 worker commits its maintenance and then exits with `cannot drop portal` on every run.

### [07.4]-[POOLER]

Every instance, development parts and fixtures included, runs PgBouncer beside its server, since every member gives `POOL_URL` and a test must meet the pooling a deployment has: a session feature passes on a direct connection and fails pooled.

Container:
- Second container from the member's image on the instance's Docker network, alias `<instance>-pgbouncer`
- Named `<instance>-pgbouncer` in its project, `zirbana.<backend>.local.<instance>-pgbouncer` under `local`
- Runs as user `postgres`, since `pgbouncer` as root exits `FATAL PgBouncer should not run as root`
- Image's entrypoint runs any command but `postgres` as root, so the container states its user
- Command `sh -c 'ulimit -n "$(ulimit -Hn)" && exec pgbouncer /etc/pgbouncer/pgbouncer.ini'`, ready by `{ tcp: 6432 }`, which `POOL_URL` names
- Its command raises its soft `nofile` to the hard limit its runtime gives a container, `ulimit -n "$(ulimit -Hn)"` before it runs PgBouncer, which user `postgres` may do
- PgBouncer raises no limit of its own, and Docker 29 gives a container 1024 soft and 524288 hard
- No `HostConfig.Ulimits` sets it, since that hard limit is read in a running container after the pooler's create body is planned
- One command serves every `scheduling` value, and under `'cluster'` K3s gives every container 1048576 for both
- Its files are written into the container at create, owned by `postgres`, mode `0600`, `limits.ini` among them empty
- PgBouncer 1.26.1 starts on an empty included file, and its log then reads `kernel file descriptor limit: 524288 (hard: 524288)`
- Debian's `pgbouncer` package holds both paths

Part's changes run in order, since PgBouncer's `auth_query` needs its server:
1. Its volume and the project's network, at once beside the apply's other preparation
2. Its server and the server's gate
3. PgBouncer and its gate
4. Its shares

`/etc/pgbouncer/pgbouncer.ini` holds:

| [INDEX] | [SETTING]                   | [VALUE]                       | [REASON]                                                          |
| :-----: | :-------------------------- | :---------------------------- | :---------------------------------------------------------------- |
|  [01]   | `[databases]` `*`           | `host=<instance> port=5432`   | One fallback routes each new database with no rewrite or recreate |
|  [02]   | `listen_addr`               | `*`                           | Unset, PgBouncer accepts Unix socket connections alone            |
|  [03]   | `auth_type`                 | `scram-sha-256`               | SCRAM alone on every connection                                   |
|  [04]   | `auth_file`                 | `/etc/pgbouncer/userlist.txt` | Holds `auth_user`'s password                                      |
|  [05]   | `auth_user`                 | `postgres`                    | Runs `auth_query`, logging into the server from `auth_file`       |
|  [06]   | `pool_mode`                 | `transaction`                 | Server connections serve one transaction at a time                |
|  [07]   | `ignore_startup_parameters` | `extra_float_digits`          | `sqlx` sends it, refused `08P01` until ignored                    |
|  [08]   | `listen_port`               | Default, 6432                 | Kept                                                              |
|  [09]   | `auth_query`                | Default                       | Reads `pg_authid`, which `postgres` reads in every database       |
|  [10]   | `max_prepared_statements`   | Default, 200                  | At zero, named statements failed `42P05`                          |
|  [11]   | `%include`                  | `/etc/pgbouncer/limits.ini`   | Last line, so a changed limit takes `RELOAD` and no recreate      |

Fallback routes each database a share or a fixture's template copy makes. `/etc/pgbouncer/userlist.txt` is the one line `"postgres" "<password>"`, the instance's password in plain text with each `"` written twice, as the auth file escapes a quote inside a quoted field: a SCRAM secret logs in only for a client that authenticated by SCRAM with a secret of equal salt and iterations, which PgBouncer's own query lacks.

`/etc/pgbouncer/limits.ini` holds `max_client_conn`, the pooler's `nofile` less 10 and each `pool_size`, then a `[users]` row per runtime role of `pool_size`, `max_user_connections`, and `max_user_client_connections`. It opens with no `[pgbouncer]` header, since an included file that opened with one dropped every key above it. The plan compares the file it renders with the bytes the pooler holds, which the share procedure reads through Docker's archive API, and the share procedure writes it where they differ, then sends the pooler `SIGHUP`, PgBouncer's signal for `RELOAD`, and the catalog's ini never changes. A missing include fails PgBouncer's start.

### [07.5]-[SHARES]

Database share `n` is spelled from its request's owner in at most 57 bytes, so `n_owner` and `n_mover` fit PostgreSQL's 63-byte names. Its roles follow from `structure`, since an app with no folder creates its own tables and no other actor does, and an app that states a folder changes structure through that folder alone:

| [INDEX] | [REQUEST]      | [ROLES]                                                    | [OWNER]   |
| :-----: | :------------- | :--------------------------------------------------------- | :-------- |
|  [01]   | No `structure` | `n`, one login role owning its database and schema         | `n`       |
|  [02]   | `structure`    | Migrator `n_owner` owning the schema, and runtime role `n` | `n_owner` |

Share runs as `postgres` on the server's port, each statement after `CREATE DATABASE` connected to database `n`, in this order:
1. `CREATE ROLE "<role>" LOGIN PASSWORD` for each role `pg_roles` lacks, since PostgreSQL 19 has no `IF NOT EXISTS` for a role
2. `CREATE DATABASE "n" OWNER "<owner>"` outside any transaction, since PostgreSQL runs none inside one and has no `IF NOT EXISTS` for it
3. `REVOKE ALL ON DATABASE "n" FROM PUBLIC`
4. Under `structure`, `GRANT CONNECT, TEMPORARY ON DATABASE "n" TO "n"`, since without `TEMPORARY` a role makes no temporary table, which ORMs use
5. Under `structure`, default privileges for role `"n_owner"` with no `IN SCHEMA`, as listed below
6. Bounds of the runtime role
7. `CREATE EXTENSION IF NOT EXISTS` for each extension of its request that `pg_extension` of the database lacks
8. Work schema, where the database names a queue or a stream
9. Structure folder, where the database is fresh

Default privileges of `"n_owner"` reach each table, sequence, and function the migrator makes later:
- `SELECT`, `INSERT`, `UPDATE`, and `DELETE` on tables to `"n"`
- `USAGE` and `SELECT` on sequences to `"n"`
- `EXECUTE` on functions revoked from `PUBLIC` and granted to `"n"`, which only the form with no `IN SCHEMA` revokes

Privilege rules:
- Default privileges, a grant on a schema, and `CREATE EXTENSION` act in the connected database
- Run from database `postgres`, they left the runtime role denied on a table the migrator made
- From PostgreSQL 15 schema `public` is owned by `pg_database_owner`, and `PUBLIC` holds its `USAGE`
- Runtime role then reads and writes with no `GRANT USAGE ON SCHEMA public`, while `CREATE` stays refused
- Share takes no cluster-wide role (`pg_read_all_data`, `pg_write_all_data`)

Observation and repair:
- Share reads `pg_database`, `pg_roles`, `pg_db_role_setting`, `has_database_privilege`, and `shobj_description`
- Inside the database it reads `pg_extension` and `pg_default_acl`
- Each kept password is tried by a login through PgBouncer: a refused login resets it, and a role without `LOGIN` takes it again
- `PUBLIC` holding `CONNECT` or `TEMPORARY`, or the runtime role lacking either, takes the grants again in database `n`
- Migrator's default privileges differing from those above take those statements again in database `n`
- `up` after a command ended between `CREATE DATABASE` and its grants so completes the share
- Fresh database whose owner differs is owned by `ALTER DATABASE "n" OWNER TO` its migrator or `"n"`, before grants and folder
- Migrator over a database `"n"` owns creates nothing in `public`, which belongs to the database's owner
- Request that gains `structure` over a database it left empty grows that way, where a refusal would leave no command to drop it
- Migrator no `structure` wants, a mover of a database with no work, and a role no share wants are retired by `NOLOGIN`
- Retired role is never dropped, and a role that keeps `LOGIN` keeps access no request wants
- No share drops an extension, a database, or a role

Bounds:
- Each runtime role takes `ALTER ROLE … IN DATABASE … SET idle_in_transaction_session_timeout = '1min'`
- `transaction_timeout` would end a long read's session, so the bound is on idle transactions alone
- Each runtime role takes a `temp_file_limit` in its database, since `temp_file_limit` holds per process
- `temp_file_limit` is the largest power of 2 in kB, at most 2^30, whose product with the limits' sum stays under half the free volume
- Free volume is read at apply by `stat --file-system` of `$PGDATA` inside the server
- Capacity is `max_connections` less `superuser_reserved_connections` and `reserved_connections`, read through `current_setting` at apply
- Engine's own roles take their limits off the capacity first: one connection for each migrator during apply, and the mover's role in each database
- Mover's role takes 2 connections per mover replica and one more, since the mover replaces each receiver's connection to each source
- Each runtime role takes `CONNECTION LIMIT` of its share of the rest, in proportion to the replicas of processes reaching its request
- Weight of a role is one more than the sum of `replicas` over every process of every app reaching its request, `once` processes included
- That one more is the session `exec` of its app holds, so a request no process reaches keeps one session
- Shares are refused only where the rest holds less than the sum of the weights
- Replica rows, machine rows, and budgets move each share at the next apply, and no row states a count
- PgBouncer's `[users]` row of each runtime role takes `pool_size` and `max_user_connections`, each its share less one session per replica
- `pool_size` unset holds each role's pool at `default_pool_size` 20, since `max_user_connections` caps a user's sum of pools and never a pool
- Same row takes `max_user_client_connections` of its share of `max_client_conn`
- Plan refuses by name a share under its replicas and one, naming the instance's budget, and an app needing more takes a second instance through `serves`
- App filling its own pool on `URL` is refused by the server past its role's limit
- `CONNECTION LIMIT` is approximate, and a lowered cap takes effect as held connections close
- Under `'cluster'` the engine runs each `ALTER ROLE … IN DATABASE … SET` itself, since CloudNativePG's managed roles set none
- At Neon the pooler takes no cap, so a share is its role's `CONNECTION LIMIT` alone
- Operator form whose pooler takes no per-user row holds a share as `CONNECTION LIMIT` alone, as at Neon
- Fixture copies' roles take no `CONNECTION LIMIT`, and their server's capacity bounds them
- `cl_waiting` and `maxwait` of `SHOW POOLS` per role are metrics, alerting before `query_wait_timeout` disconnects a client

Connection of a share procedure:
- `PgConnectOptions::new_without_pgpass()` with `host("127.0.0.1")` and `hostaddr(Ipv4Addr::LOCALHOST)`
- Port, user, password, and database set, and `ssl_mode(PgSslMode::Disable)`
- `sqlx` dials a `host` from `/` as a Unix socket ahead of `hostaddr`, and `hostaddr` ahead of any other `host`
- `PGHOSTADDR` fills `hostaddr`, and `host` comes from `PGHOST`, else names `/private/tmp` where `.s.PGSQL.5432` sits there
- Socket in `/private/tmp` is Homebrew's PostgreSQL, so both fields are stated
- `PGSSLMODE` sets the TLS default, so the mode is stated
- Every constructor reads `PGOPTIONS`, and `options()` only appends to it
- `unsafe_code = "deny"` rules out `env::remove_var`, so a share procedure run while `PGOPTIONS` is set is refused, naming it
- `PGOPTIONS='-c default_transaction_read_only=on'` reached the session

### [07.6]-[STRUCTURE]

Request's `structure` names a folder of SQL that states the whole wanted structure of its database. The diff tool takes SQL, a value built in code would be a second schema language, and delivery stays one merge.

Folder:
- Relative path with no `..` component, refused at check as `Value` at its decode path otherwise
- Joined to its app's folder, a .NET app's being its project file's folder, and a folder outside it is refused at resolve
- App whose source names no folder, as `image(...)`, reads a relative folder from the folder of the definition file stating it
- That folder is read as `file(...)` reads one, so a definition reads the same folder from any working folder
- Its `.sql` files directly inside are applied, in byte order of their names, links followed
- Subfolder holding a `.sql` file is refused at planning, since a hash over the files passed would skip it in silence
- File whose name ends `.sql` in another case (`a.SQL`) is refused at planning by its name
- Migration source of sqlx matches `.sql` by bytes and skips every other name, so no SQL file is skipped in silence
- Files of other names are no SQL, and the planner's hash and the driver's read take `.sql` files alone by one rule, so a `README` changes no hash

Fresh database (a development database at its first creation, a fixture template) takes the folder directly:
- Its files run in one transaction as its migrator, an empty database diffing to the folder itself
- Transaction ends with `COMMENT ON DATABASE "n" IS '<hash>'`, committed as the migrator with no superuser
- Hash is SHA-256 over each applied file's name and bytes in name order, each piece preceded by its length as 8 big-endian bytes
- Extensions leave the hash
- Each `up` reads the hash back through `shobj_description`
- Fresh is no comment and no relation in its schemas: a table, partitioned table, view, materialized view, foreign table, or sequence
- Relations of `pg_catalog`, `information_schema`, the work schema, temporary relations, and extension members are not counted
- Counted, PostGIS's `spatial_ref_sys` kept a failed folder's database refused for good
- Store's record holds no hash

`CREATE DATABASE` commits outside the folder's transaction, so a hash the store's record held before the folder kept a failed folder's empty database as applied forever, and one held after refused it forever. A comment issued last in the folder's transaction commits with it, and a failing second folder leaves the first hash in place.

Changes:
- Database whose comment differs from its folder's hash, or that holds relations under no comment, is changed by the diff tool
- Request that stops stating `structure` over a database holding a comment is refused by name
- Change that loses data is applied only where `allow` lists its hazard kind, in the diff tool's own words, as a committed value
- Changes that add are applied before a release replaces any process, since the new release reads what they add
- Changes that remove are applied after the old release stops and its bake ends, since an old release still reads what a removal drops

Diff tool:
- Apache-2.0 pgschema, built from its newest tag with major 19 added to `mapToEmbeddedPostgresVersion`
- Release 2.0.0 refuses a 19 server at that map before any plan, and with 19 added it planned, applied, and named a dropped column and table on 19.0
- Pgschema release that maps 19 replaces the patch
- Built from tag `v2.0.0` at its commit by Go 1.27.4 for the image's platform, and copied into it as `/usr/local/bin/pgschema`
- Built into the member's image and run as a one-off container of the instance's image on the instance's network
- `plan` and `apply` take `--plan-host` at the instance and a plan database there, since embedded mode downloads a server at plan time
- Plan host runs the folder's SQL as written, so its shared-object statements change the instance during `plan` and print no plan line
- Shared-object statements are `COMMENT ON DATABASE`, `ALTER ROLE`, and `GRANT … ON DATABASE`
- Folder holding `COMMENT ON DATABASE` is refused at planning, since that comment holds its database's structure hash
- `pg-schema-diff` is no candidate: it stops at PostgreSQL 17 and publishes no binary

### [07.7]-[IMAGE]

One image per release serves every instance, so a first `up` pulls one image and a fixture runs the server a deployment runs. The catalog's Dockerfile builds it on `ARG BASE`, the `19` tag at its newest digest at each release, read from `public.ecr.aws/docker/library/postgres:19` at Docker Hub's index digest. Debian's snapshot archive and PGDG's `trixie-pgdg-archive` serve each package at an exact version, so a rebuild installs the same files:

| [INDEX] | [PACKAGE]                     | [VERSION]          |
| :-----: | :---------------------------- | :----------------- |
|  [01]   | `postgresql-19-pgvector`      | 0.8.7              |
|  [02]   | `postgresql-19-postgis-3`     | 3.7.0              |
|  [03]   | `postgresql-19-partman`       | 5.5.1              |
|  [04]   | `postgresql-19-pg-textsearch` | 1.6.0              |
|  [05]   | `pgbouncer`                   | 1.26.1             |
|  [06]   | `pgbackrest`                  | 2.60.1             |
|  [07]   | `pgschema`                    | 2.0.0, built from its tag |

Build and publish:
- Built at each release once per platform, `linux/amd64` and `linux/arm64`, by one BuildKit solve each
- Each solve sets `SOURCE_DATE_EPOCH` of the release, `rewrite-timestamp`, and OCI media types
- Platform images merge into one index, pushed unchanged to `ghcr.io/<owner>/zirbana-postgres` and `docker.io/<owner>/zirbana-postgres`
- One build pushed to both registries, a `crane copy`, and a one-source `imagetools create` each kept one digest
- Repositories are `ghcr.io/bsamiee/zirbana-postgres` and `docker.io/bsamiee/zirbana-postgres`, tag `19`
- Personal namespaces hold a public image of a private repository, and a Docker Hub organization costs at least $30 a month
- Copy keeps every digest, so a change of owner edits the pin's repository lines alone
- GHCR's package is pushed private before the first release and made public once at it, by the owner
- Package's visibility has no REST endpoint, a public package cannot become private, and a private one takes no keyless signature
- GHCR denies an anonymous pull of a private package, so until the first release every computer builds the image
- Docker-Sponsored Open Source is not applied for: it requires public source, and Docker Hub is reached only where GHCR fails

Pin, a typed constant of the member's module:

| [INDEX] | [FIELD]        | [HOLDS]                                                                      |
| :-----: | :------------- | :--------------------------------------------------------------------------- |
|  [01]   | `repositories` | Both repository names at `:19`, in pull order                                |
|  [02]   | `base`         | `<reference>@<digest>` the local build passes as `BASE` and pulls first      |
|  [03]   | `toolchain`    | Go image by digest that builds pgschema, passed as `TOOLCHAIN` and pulled    |
|  [04]   | `epoch`        | Seconds of the release's `SOURCE_DATE_EPOCH`                                 |
|  [05]   | `platforms`    | Each platform as Docker writes one, with its `manifest` and `config` digests |
|  [06]   | Index digest   | Digest of the index a release merges                                         |

Build with its attestations reaches a different index each time, so the pin holds an index digest only once a release merges one, and a local build reaches the published platform digests under its release's epoch alone.

Pull and create:
1. Engine pulls its platform's manifest digest from each repository in turn
2. It builds the catalog's Dockerfile by one BuildKit solve where neither answers, or where `--build` is given to `up`, `exec`, or `apply`
3. Solve with no session fails `no active sessions` where an image it names is not held, so the driver pulls the base and the toolchain first
4. Pulled or built image whose id differs from the pinned digest its image store names is refused, naming both
5. Every container of the member is created from `sha256:<that digest>`, its body naming no repository

Digest a store names is the platform manifest digest on the containerd image store and the config digest on a graph-driver store. A pull by a platform manifest digest gives an image id equal to it under containerd, and a create by `sha256:<digest>` runs where another registry's name answers no such image. Docker 29 on `overlay2` gives a pulled and a built image the config digest as id and answers `No such image` to a create by manifest digest, each store refuses the other's text, and a daemon that used a graph driver keeps it on Docker 29.

Supply chain:
- Release workflow sets `provenance: mode=max` and `sbom: true`, both held in the image's index
- `build-push-action` gives a private repository `mode=min,inline-only=true`, so both are stated
- `mode=max` adds build arguments, the Dockerfile, and its steps, which the engine already distributes
- `mode=min` already names the repository, commit, and run, and Docker 29's containerd store pulls both with the image
- Each release signs by keyless cosign: `cosign sign --recursive` on the index digest in GHCR
- `regctl image copy --referrers` carries the signature to Docker Hub
- No key, notation signature, or GitHub artifact attestation is made
- Fulcio writes one certificate form for private and public repositories, adding the workflow file, ids, and visibility alone
- Key without a log verified only under `--insecure-ignore-tlog`, and notation needs a trust policy per verifier
- GitHub's artifact attestations need Enterprise Cloud for a private repository
- `imagetools create` copied no signature from a registry without the referrers API
- Engine checks no signature or attestation: containerd refuses bytes whose hash differs from the descriptor
- Pin is part of the engine's release, and a check would add a Sigstore crate, a registry read, and a trust root to prove it again

## [08]-[VALKEY]

Valkey is the member of cache and of key-value data, one image pin serving both. Redis is a product of the cache category, a data structure server for key-value workloads over a network, and Valkey forked from it before Redis changed its license.

### [08.1]-[REQUESTS]

- Apps state `cache()` or `kv()` under `needs` and receive an address, a credential, and a key prefix
- Cache requests are the same row under a self-hosted and a hosted form, since app code makes no distinction, and no field exists for one side alone
- Catalog states each category's interface (the Redis protocol), member, memory limit, eviction, and persistence
- Environments state which form serves each category by one value under `forms` of the backend or the environment
- `cache()` keys can be evicted at any time
- `kv()` requests hold data kept until its time passes or a client deletes it, never evicted: sessions, locks, and idempotency keys
- Every app's `cache()` shares one Valkey server, and each `kv()` request takes a Valkey server of its own that no other request or cache shares
- Valkey servers hold one `maxmemory-policy` each, and each `volatile-*` policy evicts by expiry alone
- Caches beside kept keys would therefore evict each kept key holding a TTL, sessions and locks among them
- Kept requests sharing one server refuse each other's writes once one fills its memory
- Valkey serves no stream: a stream is a log on PostgreSQL, and job state is the queue's
- Hosted form of the cache is `aiven.cache()`, Aiven for Valkey under `valkey_maxmemory_policy` `allkeys-lru` and `valkey_persistence` `off`
- `kv()` takes no hosted form, and a hosted form named for it is refused at planning by name with the vendor facts that refuse it

### [08.2]-[SERVER]

Valkey runs its official image by digest, configured by command arguments, variables, files on its volume, and `CONFIG SET` alone, with no image of this repository: the image takes its whole configuration that way, and an image per member adds a build and a registry for no setting.

- Command is `valkey-server --aclfile /data/users.acl --dir /data`, then the settings of its category, on port 6379 with its volume at `/data`
- Engine uploads `/data/users.acl`, owned by uid and gid 999, at each create of the container, holding the default user alone
- Default user's line is `user default on #<sha256 of a generated password> ~* &* +@all`, ended by a newline
- `nopass` default users serve any client, so the generated password guards the server from its first start
- Container variable `VALKEYCLI_AUTH` holds that password, and readiness is `{ exec: ['valkey-cli', '-e', 'ping'] }`
- `PING` answers `-LOADING` while a dataset loads, where a TCP accept passes and every share command answers `-LOADING`
- `valkey-cli ping` exits 0 under `-NOAUTH`, `WRONGPASS`, and `-LOADING`, where `-e` exits 1 under each

Each category's server runs its own settings:

| [INDEX] | [SETTING]          | [CACHE]                         | [KEY_VALUE]                     |
| :-----: | :----------------- | :------------------------------ | :------------------------------ |
|  [01]   | `maxmemory`        | 75 percent of its memory budget | 75 percent of its memory budget |
|  [02]   | `maxmemory-policy` | `allkeys-lru`                   | `noeviction`                    |
|  [03]   | `appendonly`       | `no`                            | `yes`                           |
|  [04]   | `appendfsync`      | Valkey's own                    | `everysec`                      |
|  [05]   | `save`             | `""`                            | `""`                            |

- Caches hold nothing they cannot rebuild, and with no limit the host's out-of-memory killer evicts in Valkey's place
- Full key-value servers refuse a write with `-OOM`, which its sender sees, and never evict a kept key
- Container's memory limit is its memory budget, which placement records as it does PostgreSQL's
- Quarter above `maxmemory` holds client buffers, fragmentation, and the copy-on-write of the fork each append-only rewrite takes
- Valkey 9.2 forks every append-only rewrite, and its forkless save covers RDB alone
- `maxclients` stays Valkey's 10000, which Valkey raises its own file limit to hold
- With no limit the kernel kills a key-value server and the append-only file loses its last second, and a fixed `maxmemory` ignores the machine
- Key-value servers back up through `BGREWRITEAOF` and a copy of `appendonlydir`, and a cache server holds nothing to back up
- Valkey states its telemetry as an ACL user allowed `info` alone, read by the Collector's `redis` receiver

### [08.3]-[SHARES]

Each share of either category is an ACL user named by its spelling `n`, with key prefix `n:`, and its rules are `on #<sha256 of its password> ~n:* &n:* +@all -@admin -@dangerous +info`, saved by `ACL SAVE`. The driver connects at the instance's loopback port as `default`, a port that refuses or answers nothing failing apart from a refused login, and reads each user by `ACL GETUSER`: `planner` takes the rules read back as typed values, and a user is current where they hold exactly its stated rules, off where it is `off`, and stale otherwise. A wanted user not current is set by `ACL SETUSER <user> reset` followed by its rules, a user no request wants is set `off`, and every carry of the instance ends with `ACL SAVE`, one with no change included.

- Separator `:` keeps `~n:*` from matching another share whose spelling begins with `n`
- `+@all` less admin and dangerous commands serves transactions and scripts, which a list of `+@read +@write` fails
- GLIDE, the Valkey organization's client, runs `INFO REPLICATION` as it connects and refuses to connect without `INFO`, which `-@dangerous` removes
- `ioredis` and `iovalkey` warn on every connect without `INFO` that their ready check failed
- `INFO` shows a share user the server's version, clients, memory, persistence, replication role, and command and error counts
- `INFO` also shows each database's count of keys, and no key name, value, or credential
- Shares publish and subscribe on channels under their prefix, as `&n:*` grants, which the generated doc comment of `cache` states
- In Valkey 9.2.0 `#` adds a password beside those a user holds and `reset` alone flushes them, so a user set again keeps no old password
- `ACL SETUSER` alone is lost when Docker's restart policy restarts the server, and a plan reads users from memory and plans no save
- Save that failed is made by the next `up` with nothing to change, since every carry ends with one
- `catalog` writes no share user: `drivers` writes each one after the server's gate
- Recreates upload the ACL file over the saved one, and the share procedure then makes each user again from the store's record
- Each call is bounded by 30 seconds, a timeout failing as stalled and a refusal as refused, both naming the whole command (`ACL SETUSER`) and its user

## [09]-[OBJECT_STORAGE]

Object storage holds an app's buckets on SeaweedFS by default, RustFS its other member, and on Cloudflare R2 as its hosted form.

### [09.1]-[MEMBERS]

Object storage shows why the entry rule exists, and each product stands by what it does:

| [INDEX] | [PRODUCT] | [STANDING] | [LICENSE]  | [REASON]                                                                                          |
| :-----: | :-------- | :--------- | :--------- | :------------------------------------------------------------------------------------------------ |
|  [01]   | SeaweedFS | Default    | Apache-2.0 | One binary serving S3, POSIX files, and S3 Tables, with a lifecycle pass, IAM, and an SSE key     |
|  [02]   | RustFS    | Member     | Apache-2.0 | Answers as SeaweedFS does at 1.0.7, and fetches an update check by default                        |
|  [03]   | Garage    | No member  | AGPL-3.0   | Release v2.6.0 overwrote an object under `If-None-Match: *`, refused bucket policy and versioning |
|  [04]   | MinIO     | No member  | AGPL-3.0   | Repository archived, and its README states it is no longer maintained                             |

- RustFS serves on port 9000 and takes every call of the engine under the same signing as SeaweedFS
- Both members run their official images by digest, configured by command arguments, variables, and files on their volumes alone

### [09.2]-[SEAWEEDFS]

SeaweedFS 4.55 runs its image's `server` command with these flags:

| [INDEX] | [FLAG]                              | [REASON]                                                                                      |
| :-----: | :---------------------------------- | :-------------------------------------------------------------------------------------------- |
|  [01]   | `server -s3`                        | Single production node, where `weed mini` presets an admin page, WebDAV, and development keys |
|  [02]   | `-ip=127.0.0.1`, `-ip.bind=0.0.0.0` | Advertises loopback and binds every address of its container                                  |
|  [03]   | `-s3.port=8333`                     | Port the environment's reverse proxy reaches, and the container publishes none                |
|  [04]   | `-volume.preStopSeconds=1`          | 10 s made a stop take 12 s, which Docker's 10 s ended by `SIGKILL`, and 1 s exits 0           |
|  [05]   | `-master.telemetry=false`           | No request leaves for SeaweedFS's telemetry                                                   |
|  [06]   | `-s3.autoCreateBucket=false`        | Buckets exist only where a share creates them                                                 |
|  [07]   | `-s3.iam.readOnly=false`            | S3 port takes IAM writes only under it                                                        |
|  [08]   | `-metricsPort=9327`                 | Machine's Collector scrapes it, and it publishes no host port                                 |

- `-s3.allowedOrigins` keeps its default `*`, since each bucket answers a preflight by its own CORS rule and the server's serves the rest
- Under any other list SeaweedFS 4.55 hands 403 on as an error code at a preflight to `/` or a health path from an origin outside it
- That preflight ends its connection with no answer and logs a panic stack, which an empty list showed on each request while `*` answered 200
- Entrypoint of the image prefixes `weed` to a first word it has no case for
- Its `server` case adds `-dir=/data`, `-master.volumeSizeLimitMB=1024`, and `-volume.max=0` where the command holds none, so it names none
- Each bucket is a collection of its own, and SeaweedFS 4.55 grows 7 volumes for a collection at its first write
- Under `-volume.max=0` a disk holds as many volumes as its unclaimed space over 1024 MiB, each volume claiming its unused room
- Under 8 slots a third bucket's first write answered 500 `No writable volumes and no free volumes left`, since the first buckets held 7 volumes and 1
- Engine sets `WEED_MASTER_VOLUME_GROWTH_COPY_1` to the instance's count of volume servers, 1 on a machine, so an empty bucket refuses no other bucket's write
- Instance joins a Docker network of its own beside its environment's reverse proxy, so no app reaches its filer, master, volume, or Iceberg port
- Readiness is `{ http: ':8333/healthz' }`, probed by the engine's probe helper
- Callers reach the S3 port through the proxy, its handler answers 503 while draining, and the filer's `:8888/healthz` says nothing of that port
- Engine sets `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY` of the container to a generated admin key
- With no identity every request passes, and both variables make an admin identity from the first start with no `-s3.config` file to write
- Engine sets `WEED_S3_SSE_KEK` to a generated key-encryption key of 64 hex digits, which the store keeps beside the admin key
- With no key an SSE-S3 write answers `500 InternalError`, and the variable turns SSE-S3 on
- SeaweedFS 4.55 decodes `WEED_S3_SSE_KEK` as 64 hex digits and refuses other text
- `WEED_S3_SSE_KEY` takes any text through HKDF, is refused beside `WEED_S3_SSE_KEK`, and is refused once its filer holds a key

SeaweedFS backs up through `weed filer.backup` with no `-doDeleteFiles` into the environment's `backup` bucket, which keeps each object's earlier versions apart from the source's deletes. The writer removes no restore point, expiry alone owns retention, and a restore reads the backup alone into an empty destination. `-doDeleteFiles` deletes in the destination, where the backup key holds no delete, and a mirrored current tree is no restore point.

- Each source bucket backs up under a `directory` of its own, since the sink writes keys relative to `-filerPath`

### [09.3]-[SHARES]

Each bucket share `b`, its spelling, is made on the S3 port by `CreateBucket` of `b`, then IAM `CreateUser` of `b`, `CreateAccessKey` with the key id and secret the record holds, and `PutUserPolicy` named `b`. The policy allows `s3:GetObject`, `s3:PutObject`, `s3:DeleteObject`, `s3:ListBucket`, `s3:GetObjectTagging`, and `s3:PutObjectTagging` on `arn:aws:s3:::b` and `arn:aws:s3:::b/*` alone.

- Shares of a bucket under `lock` allow `s3:GetObject`, `s3:PutObject`, and `s3:ListBucket` alone
- Apps read, write, list, and tag their objects and delete no bucket, which `Admin:<bucket>` allows
- No SDK sends `WriteAcp` unasked, so the policy grants none
- Keys made so write and list their own bucket alone and are refused every IAM write
- Spellings ending `-s3alias` are refused at planning by name: SeaweedFS 4.55 refuses such a bucket, and app `x` with key `s3alias` spells one
- Share procedure observes by an admin-signed `HeadBucket`, IAM `GetUser`, `ListAccessKeys` with each key's `Status`, and `GetUserPolicy`

Observed state maps to calls:
- Bucket absent -> `CreateBucket`
- User absent -> `CreateUser`, `CreateAccessKey`, and `PutUserPolicy`
- Record's key absent from the user -> `CreateAccessKey`
- Record's key `Inactive` -> `UpdateAccessKey` with `Status=Active`
- Policy that differs from the stated one -> `PutUserPolicy`
- Another active key of the user -> `UpdateAccessKey` with `Status=Inactive`
- Share no request wants -> `UpdateAccessKey` with `Status=Inactive` for each active key

Retiring sets a key's status and never the user's:
- Each `UpdateAccessKey` step states the status it sets, and one value reads `ListAccessKeys`' `Status` and writes it
- SeaweedFS 4.55's IAM API on the S3 port serves `SetUserStatus`, `UpdateAccessKey`, `GetUser`, and `ListAccessKeys`
- `GetUser` returns the name alone, and `ListAccessKeys` reports each key's `Status` and never the `Disabled` that `SetUserStatus` sets
- Users retired by `SetUserStatus` read as active, and one asked for again is never enabled
- `UpdateAccessKey` sets what `ListAccessKeys` reads, and authentication refuses that key
- Uploads by an `Inactive` key answer 403, and its bucket's objects stay
- `weed shell` serves the lifecycle pass alone

### [09.4]-[SIGNING]

Every call of the engine on a self-hosted object storage member is a presigned URL from `signing::sign` of `rusty-s3` for service `s3`, and each read back is presigned too. No `Authorization` header is signed, so no second signer enters. IAM calls and bucket-option calls sign a `content-md5` of their body. An IAM call is a `POST /` whose parameters sit in its form body (`Action`, `Version` `2010-05-08`), sent by `hyper` under a URL that expires within 60 s.

- `rusty-s3` enters with `default-features = false` and `aws-lc-rs`, the crypto `hyper-rustls` builds, beside `md-5`
- `rusty-s3` 0.12.0 signs presigned URLs alone, over `UNSIGNED-PAYLOAD`
- Admin URLs with no signed `content-md5` serve any IAM body until they expire
- SeaweedFS reads IAM parameters from the form alone and checks `Content-MD5` after every signature
- Default `full` feature of `rusty-s3` brings a second `base64`, which the bans refuse
- `reqsign-core` 3.3.4 needs `anyhow`, and `aws-sigv4` 1.6.6 needs `time`
- SeaweedFS 4.55 and RustFS 1.0.7 take every call presigned, read each back, and refuse a `content-md5` of another body
- R2 answers 400 to a presigned `CreateBucket` and presigned `?versioning`, `?cors`, and `?lifecycle`, and B2 501 to a presigned `CreateBucket`
- R2 takes no bucket call through S3, so its options go through Cloudflare's API with a bearer token, set and read back
- `cloudflare_r2_bucket_cors`, `cloudflare_r2_bucket_lifecycle`, `cloudflare_r2_bucket_lock`, and `cloudflare_r2_custom_domain` call that API

### [09.5]-[OPTIONS]

`bucket(...)` takes these options, which the engine sets with its admin key, reads back by each plan, and sets again where they differ:

| [INDEX] | [OPTION] | [DEFAULT] | [SELF_HOSTED]                                          | [R2]                                                 |
| :-----: | :------- | :-------- | :----------------------------------------------------- | :--------------------------------------------------- |
|  [01]   | `public` | `false`   | `PutBucketPolicy`                                      | `cloudflare_r2_custom_domain`                        |
|  [02]   | `expire` | Never     | Lifecycle `Expiration`                                 | `deleteObjectsTransition` of `Age`                   |
|  [03]   | `lock`   | `false`   | Proxy rule setting `If-None-Match: *`, no delete grant | `cloudflare_r2_bucket_lock` of `Age` or `Indefinite` |

- Share's own key is refused every call of the table, so an app's key changes no option
- Every form holds every option, so no bucket option is refused as `Unhonored` by a form
- `public: true` serves an anonymous `GET` and `HEAD` of each object at `<PUBLIC_URL>/<key>`, a listing and every write staying signed
- `public` is a bucket policy of `Principal: *` and `s3:GetObject` on `arn:aws:s3:::<bucket>/*` on a self-hosted member
- Under such a policy SeaweedFS serves an anonymous `GET` and refuses an anonymous `PUT` and listing
- `public` under R2 is a custom domain on the environment's zone, which sits in the R2 account, and never `r2.dev`, which Cloudflare rate-limits
- One Cloudflare API call attaches that domain with the bearer token alone, and R2 writes the zone's record at the attach and removes it at the detach
- `PUBLIC_URL`'s host is one label under the zone on R2, since Universal SSL covers first-level names alone
- Every bucket holds one CORS rule: `GET`, `HEAD`, `PUT`, and `DELETE` from `*`, every request header, `ETag` exposed, a max age of 3600 seconds
- Rule's methods are those R2 presigns, and `*` refuses nothing a presigned URL allows, since its signature is its whole authority
- Every bucket's lifecycle list aborts an unfinished multipart upload 7 days after it starts, R2's own default, which a written list replaces
- `expire` is a time in whole days, and a time of no whole days is refused at its path as `Value`
- `lock: true` lets no app key delete, hide, or replace what a key shows, from its first write until `expire` removes it, on every form
- R2 holds `lock` by a lock rule of prefix `""` and condition `Age` of `expire`'s days, or `Indefinite` with no `expire`
- R2's rule refuses an overwrite, a delete, and a multipart completion over a present key with 409
- Self-hosted members hold `lock` through the environment's reverse proxy, which sets `If-None-Match: *` on every `PUT` and `POST` but one to an unlocked bucket's path, `/<bucket>` or under `/<bucket>/`
- SeaweedFS and RustFS answer such a write over a present key with 412 and take one of racing writes to a new key
- SeaweedFS reads no `s3:if-none-match` condition, and RustFS reads it only where a client sends the header, so neither server requires the header itself
- Shares of a locked bucket hold no delete and no tagging, so an app's delete answers 403 and its rename is refused
- Self-hosted instances publish no host port, and their environment's reverse proxy is every caller's one route to their S3 port, admin calls included
- Locked buckets stay unversioned, and adding or removing `lock` changes the proxy's rule and the share's policy in place
- Under `'cluster'` an `HTTPRoute` filter `RequestHeaderModifier` sets the header, and a `NetworkPolicy` admits the instance's ports from the Gateway alone

`weed server -s3` stores lifecycle rules and applies none, since the admin server's scheduled job or a pass by hand alone applies them. The engine runs `s3.lifecycle.run-shard -shards 0-15 -s3 localhost:18333 -events 0` through `weed shell` in an exec in the member's container, one call over every bucket, at each start of `up` and every 24 hours while `up` runs, and on a machine a supervisor timer runs it. The command refuses a call with no shard or no `-s3`, and loads every bucket's rules in one pass over 16 shards.

- Piped `weed shell` exits 1 where the command returns an error: no `-s3`, a delete that cannot reach the S3 gRPC port, or a walker's halted outcome
- It exits 0 on a replay pass halted by `RETRY_LATER` or `BLOCKED`, on deletes an object lock skips, and on malformed rules, printed as `warning:` lines
- Such a pass prints `shards 0-15 complete; cursors checkpointed` as a full one does, so its exit status shows no halted pass and no skipped delete

### [09.6]-[VENDOR_BUCKETS]

- Buckets the engine names at a vendor, for a share under `forms`, are `<backend>-<environment>-<share spelling>-<hash>`
- `<hash>` is 8 hex digits of the SHA-256 over the vendor account id, the backend, the environment, and the share spelling
- Name part before the hash is cut so the whole name holds 63 characters at most
- Buckets a writer names are held as written, for the vendor to refuse
- B2's names are global across every account and 6 to 63 characters, and R2's are unique per account and 3 to 63
- Both take lowercase letters, digits, and hyphens, with no hyphen at either end
- B2 refuses a bucket name starting `b2-`, reserved for Backblaze, and B2 holds a backend's `backup` buckets
- Check refuses a backend named `b2` or starting `b2-` where B2 holds any of its buckets, naming Backblaze's reserved prefix

## [10]-[QUEUES_AND_STREAMS]

Queue and stream are catalog categories, and PostgreSQL serves both through the work schema, SQL of the worker's own.

### [10.1]-[STORES]

Each category has one store:
- Queues sit in PostgreSQL, in each queue's home database, with no server of their own
- Streams are logs, each in a database of its own on the environment's PostgreSQL instance
- No cache serves a queue or a stream, since a cache evicts, and Valkey serves no stream
- NATS JetStream is no member of the stream category: the log outran it at full durability and read every entry while partitions dropped
- Transactional sends need receipts in PostgreSQL whatever serves a stream, and NATS holds each id it deduplicates in memory
- No queue uses pgmq: it fences by `read_ct`, its upgrades alter its tables, and its table holds no delivery token, key, or operation
- No queue uses pg_partman: its convert fails on a `-` in a name, at 47 characters, and beside `_default`
- PostgreSQL's image holds no pgmq, and pg_partman stays in it as an extension a request creates, outside the preload

### [10.2]-[HOMES]

Each queue has one home database, which holds its jobs and where its workers lease:
- Private queues are homed in their app
- Named queues are homed in the one app whose `needs` holds each as `receive(<queue>)`, every other app naming it a sender
- Receiving apps home a queue in their one PostgreSQL request
- Apps holding more than one PostgreSQL request name one by `database` on `receive(<queue>, { database })` or `queue({ database })`
- Apps holding no PostgreSQL request home each queue in a database of that queue's own, spelled from its owner `<app>.<key>`
- Spelling from the owner keeps every home in place when an app adds a key
- Such databases, and a stream's, keep a database's limit of 57 bytes of owner text
- Senders holding no PostgreSQL request send into the home under a role granted `send` and `emit` alone
- Workers and senders reach a home at the pooled endpoint, since the work schema takes transaction locks alone
- Queue names are column values of the work schema, which nothing cuts

Homes follow `receive`, since a completion joins only a transaction on its home's database and nothing of a worker's sources reaches a plan. Queues of one app can commit in separate databases. The field is `database`, since `in` is a keyword of Python, C#, and Rust.

Refusals of a home, each naming the queue or the app:

| [INDEX] | [REFUSED]                                                                     | [WHEN]          |
| :-----: | :---------------------------------------------------------------------------- | :-------------- |
|  [01]   | Named queue that no app receives                                              | Check           |
|  [02]   | Named queue that more than one app receives                                   | Check           |
|  [03]   | App receiving a queue among more than one PostgreSQL request with no database | Check           |
|  [04]   | `database` naming no PostgreSQL request of its app                            | Check           |
|  [05]   | `serves` naming a queue, whose home its receiver derives                      | Planning        |
|  [06]   | Worker over a queue not homed at its `URL`, naming the receiving app          | Its first lease |

### [10.3]-[WORK_SCHEMA]

Work schema SQL is one file, `crates/worker/src/postgres.sql`, which the catalog's PostgreSQL form reads with `include_str!` and holds as `WORK`. No crate edge joins an engine crate and the worker crate, the published worker crate must hold the file, and the engine and `install` install one text.

Schema's version is stated once, in `postgres.version` beside that script:
- Worker's `VERSION` and the catalog's `WORK_VERSION` each `include!` that file, so neither crate restates the number
- Each installer sets `zirbana.version` to it by `set_config` for the install's transaction, before the script runs
- Script writes `zirbana.self`'s version from `current_setting('zirbana.version')`, so an installer that sets none fails the install

Engines install it in every PostgreSQL database of every app that names a queue or a stream, and in each stream's database. In a program with no backend, the worker library's `install` installs it, given each home's name, whether it is a stream, its retention, and the roles it admits.

Installing a database:
1. Engines grant the database's mover `CONNECT, CREATE`
2. Movers run the SQL under an advisory transaction lock, so the mover owns every object
3. Databases holding another version of the schema are refused by `DriverError::Version`, naming the version held
4. Engines revoke `EXECUTE` of `PUBLIC` on the schema's functions
5. Runtime roles of the database's name take `USAGE` and every right on the schema's tables, sequences, and functions
6. Each database takes one `zirbana.queue` row per queue and stream its app names, through `zirbana.home` where it is the home, a home row listing each sender role it admits
7. Rows of a queue homed elsewhere name the home's app as `receiver`, and a stream's database holds the stream's home row

Relations of the schema:

| [INDEX] | [RELATION]          | [HOLDS]                                                                                            |
| :-----: | :------------------ | :------------------------------------------------------------------------------------------------- |
|  [01]   | `zirbana.self`      | One row: schema version, database's origin id, restore window, last lift and its writers           |
|  [02]   | `zirbana.queue`     | Per queue: stream or not, receiver where homed elsewhere, retention, home's window, floor, senders |
|  [03]   | `zirbana.job`       | Jobs of every queue homed in the database, state `waiting`, `done`, or `dead`                      |
|  [04]   | `zirbana.outbox`    | Sends and emissions bound for another home, ordered by a sequence, with digests                    |
|  [05]   | `zirbana.received`  | Receipt per admitted id: origin, digest, job, disposition, acceptance number                       |
|  [06]   | `zirbana.high`      | Highest acceptance number the home admitted                                                        |
|  [07]   | `zirbana.slot`      | Schedule slots per queue                                                                           |
|  [08]   | `zirbana.op`        | Steps, sleeps, and waits of a run by ordinal, with outcomes                                        |
|  [09]   | `zirbana.wait`      | Open waits by job and name, with deadlines                                                         |
|  [10]   | `zirbana.event`     | First emission per queue and name                                                                  |
|  [11]   | `zirbana.intake`    | Stream sends waiting for a position                                                                |
|  [12]   | `zirbana.head`      | Per stream: next position, range width, allocation, dropped count                                  |
|  [13]   | `zirbana.log`       | Stream entries, partitioned by `(stream, position)`                                                |
|  [14]   | `zirbana.partition` | Per log partition: its stream, its lowest position, and its table                                  |
|  [15]   | `zirbana.reader`    | Per stream and group: position, token, deadline                                                    |

- Keys take a unique index over waiting jobs alone, so a key is free once no waiting job of its queue holds it
- Jobs, outbox rows, intake entries, slots, heads, and readers name their queue by the text the writing function checked, under no foreign key, since a key on `zirbana.queue` holds every concurrent writer on that one row's lock
- Structured shares take a database holding only the schema's relations as fresh

Errors the schema raises, each inside its caller's transaction, aborting that transaction with every effect beside the call:

| [INDEX] | [CODE]  | [RAISED_BY]                                                                                              |
| :-----: | :------ | :------------------------------------------------------------------------------------------------------- |
|  [01]   | `ZW001` | Lease call whose delivery no longer holds its job, or stream call whose token lapsed                     |
|  [02]   | `ZW002` | Queue or stream name the database does not know, naming it                                               |
|  [03]   | `ZW003` | Stream's send stating `key` or `delay`, or an emission to a stream                                       |
|  [04]   | `ZW004` | Replay meeting a step name other than its next recorded one                                              |
|  [05]   | `ZW005` | Call outside a name's home, naming its receiving app, or a lease on a stream and a group read on a queue |
|  [06]   | `22004` | Wait stating no timeout                                                                                  |
|  [07]   | `23514` | Headers that are no object of text values                                                                |
|  [08]   | `42P01` | `zirbana.dropped` naming a position at which no log partition of its stream begins                       |
|  [09]   | `42501` | Send or emission by a role with no table right of the schema and absent from the name's home row         |

### [10.4]-[ROLES]

Each grant is made per database, never by default privileges, which would grant every later queue of every app:
- Movers hold a login role `<database>_mover` in each database holding the work schema, and own the schema there
- Movers own the schema, since attaching a partition needs ownership
- Senders holding no PostgreSQL request hold a login role spelled from their own owner text, 63 bytes at most
- Such a sender's role takes `CONNECT` on the home, `USAGE` of schema `zirbana`, and `EXECUTE` of `zirbana.send` and `zirbana.emit` alone
- Such a role sends and emits only to the queues whose home row lists it, and every other queue of that home refuses it
- Receivers and senders holding a database take no role of their own, and their runtime role serves
- Relays hold a role in each app's database that leases and completes that app's integration queues alone
- `zirbana.send` and `zirbana.emit` run as their owner with `search_path` fixed to `pg_catalog, pg_temp`, so a role with no table right sends

### [10.5]-[SENDING]

`zirbana.send(name, message, key, delay, headers)` is public by this product's documentation, so a process sends without the worker library and inside its own transaction, as River, pg-boss, and Graphile Worker let a caller enqueue. App code sends through its own database's connection.

Each send returns its id:
- Outside a handler's transaction, ids are `uuidv7()`
- After `zirbana.complete`, `zirbana.step`, `zirbana.sleep`, or `zirbana.wait` in a handler's transaction, the n-th send after it is `md5(<job>/<ordinal>/<n>)` as a uuid
- `<ordinal>` is that call's operation ordinal, and 0 after `complete`
- Reruns after a rollback or a restore send the same ids, so a resend meets its receipt, and separate sends in one step hold separate ids

Where a send goes:
- Apps send from a transaction on any of their PostgreSQL databases, and the mover takes from each
- Each such database holds the work schema and a row per queue and stream its app names
- In a queue's home, a send inserts a job visible after its `delay`, and a key a waiting job holds merges the send into that job
- Merged sends return the id of the job that holds their key
- In a stream's database, a send enters the stream's intake
- Elsewhere a send commits an outbox row with a digest of its message, which the mover admits into the home
- Stream sends refuse `key` and `delay` by name
- Cores gather one process's concurrent sends into statements of payloads within `work_mem`, at least one each, and send each alone where one is refused

`zirbana.emit(queue, name, payload)` records an event for waiting runs. In the queue's home it keeps the first emission per queue and name and wakes each run waiting on it, and elsewhere it commits an outbox row the mover admits as an event.

Schedules enqueue a slot by one statement, `zirbana.schedule(name, due)`. It inserts the slot row, deletes that queue's slot rows older than one day before the slot, and sends the slot's instant in RFC 3339 UTC as a JSON string only where the insert took. Keys free once their job finishes, so a slot row outlives its job, and one day passes any clock skew between replicas.

### [10.6]-[LEASES]

`zirbana.lease(name, attempts, lease, cause, wanted)` takes up to `wanted` of the earliest visible waiting jobs of its queue `FOR UPDATE SKIP LOCKED`, counts one attempt of each, and sets each one's `delivery` to a new `uuidv7()` and its `lease_until` and visibility to the lease's end. Jobs whose attempt passes `attempts` go dead in that statement with header `dead` holding `cause`, the core's word `attempts`, and further jobs are taken in their place, so one statement fills every free slot of a worker.

Floors:
- `zirbana.lease` reads its queue at or past the queue row's `floor`, the earliest instant a waiting job of that queue can still be visible
- Leases and completions leave index entries a held snapshot keeps, and a read from the floor walks none older than one lift
- Every write of `visible_at` sets it at or after the clock it reads, and reads that clock while holding `ROW EXCLUSIVE` on `zirbana.job`
- Admitted jobs and jobs a home move copies are visible no earlier than their write
- `zirbana.lift()` raises each home queue's floor to the earlier of its last recorded instant and the queue's earliest waiting `visible_at`
- `lift` raises floors only once no transaction it recorded holding `ROW EXCLUSIVE` on `zirbana.job` remains in `pg_locks`, then records the instant and those holders anew
- Floors never fall, and a value a lift computes stays safe, so movers lifting at once lose time and never a job
- Writers of other tables and of other databases never hold back a lift

Calls on a lease:
- `complete`, `renew`, `fail`, `step`, `sleep`, and `wait` name a lease by its job's id and its delivery token
- Each locks the job's row and raises `ZW001` unless that delivery holds the job and `lease_until` is past `clock_timestamp()`
- `clock_timestamp()` decides, since `now()` holds the transaction's start
- `complete` marks the job `done`, and `renew` moves its lease's end
- `fail` makes the job visible again after its retry delay, or marks it `dead` with its cause as header `dead`
- Sleeps and waits that suspend a run clear `delivery` and `lease_until`, give back the attempt, and make the job visible at its deadline
- `complete`, `step`, `sleep`, or `wait` called first in a handler's transaction names its job for the sends after it

Delivery tokens fence every store: a lease that lapsed and that no other reader replaced still raises `ZW001`, where a fence by read count let it complete.

### [10.7]-[RECORDS]

What an app's accessor returns for a queue or a stream, `store` being `postgres` for both:

| [INDEX] | [REQUEST] | [PROPERTIES]                         | [URL_NAMES]                                         |
| :-----: | :-------- | :----------------------------------- | :-------------------------------------------------- |
|  [01]   | Queue     | `STORE`, `URL`, `NAME`, `TLS`        | Home, or a sender's first PostgreSQL request by key |
|  [02]   | Stream    | `STORE`, `URL`, `NAME`, `APP`, `TLS` | Stream's database                                   |

- Queue records name the home in `URL` for the receiver and for a sender holding no PostgreSQL request
- Senders holding PostgreSQL requests name their first by key in every queue record, since a library send joins no transaction
- Any database of such a sender is a source, so its pick decides only where a library send enters
- One sending database per app gives its process one pool and one gathered statement for every queue it sends to
- `APP` of a stream is the reading app's name, which its worker's group takes
- `retention` is a field of a queue request (`queue('uploads', { retention: '7d' })`, or `queue({ retention })`), 7 days where unstated
- Queue retention sits in the queue's `zirbana.queue` row, which `install` writes in a program with no backend
- Workers' `queue(r.uploads)` takes no retention, since retention is a property of the stored queue and programs share one named queue
- `retention` is a field of a stream request (`stream({ retention: '3d' })`), 7 days where unstated, held in the stream's `zirbana.queue` row

### [10.8]-[MOVER]

One mover runs per environment: the worker core's own program, as a derived process, with 2 replicas in a cluster. It carries sends between databases and runs retention.

Each transfer takes a source's unacknowledged outbox rows bound for one home by a read holding no lock, then admits them in one transaction of the home. Admission locks the home's high-water row, looks each id's receipt up first, and makes a job, a merge, an intake entry, or an event only for an id holding none. It then inserts that id's receipt once with its disposition and the home's acceptance number, and raises the home's high-water in that transaction. Sources then mark each row acknowledged with its acceptance number. Ids met again answer `duplicate`, or `conflict` where the digest differs.

Passes:
- Each take carries the rows whose JSON, as it returns them, fits its session's `work_mem`, and at least one
- Intake moves, retention deletes, and the analytical read carry the rows whose stored size fits it, since their rows stay in the server
- Stored size counts a compressed message at its compressed bytes, so a message of one repeated character stores far fewer bytes than a take returns
- `work_mem` bounds sorts and hashes alone, and a pass builds its rows into one value, so the pass applies that bound itself
- Admission raises the home's high-water once per pass
- Each pass over a database calls `zirbana.lift()` once

Dispositions of an admitted row:

| [INDEX] | [DISPOSITION] | [MEANS]                                     |
| :-----: | :------------ | :------------------------------------------ |
|  [01]   | `job`         | New job, or entry of a stream's intake      |
|  [02]   | `merged`      | Merged into the waiting job holding its key |
|  [03]   | `event`       | Emission recorded for waiting runs          |
|  [04]   | `duplicate`   | Id admitted earlier with the same digest    |
|  [05]   | `conflict`    | Id admitted earlier with another digest     |

Receipts and restores:
- Windows are the oldest point `zirbana restore` accepts for a database's form, and `zirbana restore` refuses a point past one
- Homes drop a receipt only for an id its source reports settled: acknowledged longer ago than the larger of both windows and one day, or gone
- Sources delete acknowledged rows past the larger of both windows and one day
- After a home is restored, each source reopens the rows whose acceptance number passes the restored high-water, then the mover resumes
- Receipts kept until their source's word admit each id once, where retiring receipts by age admitted one twice

Retention, run once a minute in passes of the same bound:
- Finished and dead jobs past their queue's `retention` are deleted
- Receipts their source settled are deleted
- Operations, waits, and events of finished runs past retention are deleted, and those of an unfinished run outlive every retention
- Each log partition whose newest entry passes its stream's `retention` is detached `CONCURRENTLY` and dropped
- No extension removes rows by age on PostgreSQL 19, and detaching under reading refused no read

Polling:
- Movers poll each source, and each home's workers poll the home, with no `LISTEN`
- Plans placing a polled database on a scale-to-zero form state the compute it keeps awake per compute
- Databases of one Neon project share one compute, since Neon bills compute and suspends it after five minutes with no query

### [10.9]-[STREAMS]

Each stream is a log in a database of its own on the environment's PostgreSQL instance:
- Apps holding a PostgreSQL request send through their outbox, and apps holding none send into the stream's intake
- Movers give each intake entry its position under the stream's head row lock, in order of send time
- Logs are partitioned by `(stream, position)` in ranges of the head row's `width`, 200,000 positions, the next 3 attached ahead
- Each worker reads as group `<app>/<name>` past its kept position, `<app>` being the stream record's `APP` and `<name>` the worker's
- Replicas of a worker share its group, and one holder reads under a token and a deadline in the stream's database
- `concurrency` above one on a stream worker is refused, and each worker reads one stream or one queue
- Stream workers that state no `from` begin at `'start'`, the first kept entry, since a web process can send before a new group exists
- `from` acts once, at its group's first claim, and a later change of it moves no group's position

Reading:
- `zirbana.claim(stream, group, from_start, lease)` makes the group's row at its start and takes the token where none holds or it lapsed
- Workers read windows and hand their handler one entry at a time
- `zirbana.hand(stream, group, token, want, from, lease, size)` completes every entry below `want` and returns up to `size` entries from `from`, at most `work_mem` of them by stored size and at least one
- `hand` counts the first entry's delivery in the group's `attempt` and every later one as 1, and keeps the last position returned as `reach`
- `hand` renews the group, and commits with `synchronous_commit` off
- Holders whose claim finds `position` at or below `reach` read one entry at a time until past it
- `from` is one past `reach` for a read ahead, and `want` for a retry, which reads the retried entry again
- Cores keep one read in flight while their handler works the window before it
- Each read asks for what its handler finishes in the time the previous read took, by the handler's busy time, and one where nothing is measured
- Windows so hold what a handler takes in one round trip, the least that leaves it never idle, so a crash replays the fewest entries alone
- `zirbana.renew(stream, group, token, lease, want)` renews the group and completes below `want`, or releases it

Retry and dead entries:
- Retries of an entry hold the group's position, and read a window from that entry again after its stated delay or the backoff
- Failures without retry, and retries past `attempts`, are written by `zirbana.park` as a dead job of the stream in the stream's database
- Parked entries name their group, position, and cause, are kept for the stream's `retention`, and the group moves past them
- Timeouts, crashes, and shutdowns past grace each count one attempt
- Next holders hand each entry up to `reach` alone, once the group's lease lapses or is released

Stream envelope ids are `md5("<send id>/<group>")` as a uuid, the log keeping each send's id. Deliveries are the group's token, and times the entry's. Stream handlers' context holds `id`, `delivery`, `attempt`, and `key`, and no `step`, `sleep`, or `wait`.

Bounds:
- `retention` is the one word bounding a stream
- Streams of one instance share a quarter of its volume's free space at apply evenly, recorded in each head row
- Plans print each stream's allocation with its time to fill at 1, 10, and 100 entries a second
- `serves` gives a stream its own instance's quarter whole
- Movers attaching a partition past the allocation drop the oldest, counting its unread entries in the stream's `dropped` metric
- `dropped` holds an alert
- Positions a group's read skips, dropped before it read them, count in that group's `dropped` metric at the read that meets the gap
- Workers lagging past retention or the allocation lose the entries they did not read
- Refusing new entries at a bound would move a transactional sender's bytes into its outbox on the same volume
- Kafka, NATS, and Valkey each bound a log by size beside age

### [10.10]-[MOVEMENT]

Movers move a stream into an analytical database where its app's `clickhouse()` request lists it under `streams`:
- `streams` holds stream requests of its own app, printed by key, and a stream listed by more requests moves into each
- Table is the stream's key in the request's database, a ClickHouse identifier with no quoting
- Derived tables are `(position UInt64, at DateTime64(6, 'UTC'), payload JSON) ENGINE = MergeTree ORDER BY at`, made by the member's share procedure
- `JSON` keeps each path of an entry as a column, where `String` parses at each query, `Variant(JSON, String)` holds an object as text, and `Dynamic` loses its keys
- Stated tables are tables of the request's `structure` named by a moved key, and replace the derived one
- Request with no `structure` holds derived tables alone, and its plan reads no SQL
- Plans print each table as `derived` or `stated`
- Plans refuse a stated table lacking `position`, `at`, or `payload`, or typing `position` other than `UInt64` or `at` other than `DateTime64(6, 'UTC')`
- `position` and `at` take fixed types, since ClickHouse wraps a position too wide for `UInt8` and truncates a time in silence
- Inserts name `position`, `at`, and `payload`, so an `EPHEMERAL` `payload` feeds `DEFAULT` columns and stores no JSON
- Each movement reads as group `<app>.<key>` of its request, which no worker's group `<app>/<name>` can equal
- Windows insert as one synchronous block under `insert_deduplication_token` `<stream>/<group>/<first>-<last>`
- One refused row refuses its block, so a refused window is halved until each refused entry stands alone
- Each refused entry is parked naming its group, its position, and ClickHouse's error
- Derived table refuses an entry whose JSON is no object
- Switch to a stated table holds the group and renames the derived table `<key>_derived`
- It copies those rows through the stated table's defaults under one token, and resumes
- `<key>_derived` is kept until `zirbana delete`, and a stated table of that name is refused
- Stated table leaving the `structure` while its stream stays under `streams` is refused, since its kept columns cannot rebuild a derived `payload`
- Every table and view target deduplicates by the member's `non_replicated_deduplication_window`
- Hosted ClickHouse creates every `MergeTree` as SharedMergeTree, so derived and stated tables are the same under every form
- ClickPipes, `MaterializedPostgreSQL`, and a refreshable view over `postgresql()` move nothing
- ClickPipes runs at ClickHouse Cloud alone over a replication slot, `MaterializedPostgreSQL` is experimental, and the view keeps no position

## [11]-[WORKER_LIBRARY]

Worker library code builds background work of any program, a self-hosted backend's or one with no backend, and knows nothing of infrastructure.

### [11.1]-[SCOPE]

What a worker is:
- Worker processes are a process type of an app, as twelve-factor gives background tasks to a worker process and HTTP requests to a web one
- Workers are app code written against the worker library, and no app requests one as a part
- Running a worker as a vendor's function (Cloudflare Workers) is outside the first spec
- Sources are `queue`, `stream`, and `schedule`, and `memory()` returns a queue with no store
- No source listens for HTTP, since no worker library has an HTTP listener as a source, and a vendor's events reach a queue through the relay
- Nothing of a worker's sources reaches a deploy: a worker process is long-running, its sources run inside it, and its store keeps it correct
- Payloads are JSON on the wire, typed where each language wraps a queue, with no schema across languages, since no peer publishes one
- Links to a backend are plain data, the record an app's accessor returns or that value stated by hand

What each source rests on:

| [INDEX] | [SOURCE]   | [MECHANISM]                                                                  |
| :-----: | :--------- | :--------------------------------------------------------------------------- |
|  [01]   | `queue`    | Delivery token and deadline per lease in the work schema, leases as attempts |
|  [02]   | `stream`   | Group `<app>/<name>`, its position and token in the stream's database        |
|  [03]   | `schedule` | One slot row per time slot in its queue's home, so each slot enqueues once   |
|  [04]   | `memory()` | Core's own task, holding every promise of a queue but durability             |

### [11.2]-[LAYERS]

One core in Rust serves every language, as Temporal binds one core under each SDK:
- Crate `worker`, published as `zirbana-worker`, holds the core and its Rust API as modules
- Stores are modules of the core: `postgres`, the work schema behind a Cargo feature, and `memory` with none
- Decisions (retry and backoff, lease schedule, dead work, cron arithmetic, shutdown order) are one module with no I/O, clock, or runtime
- One tokio runtime serves a process: the core runs on the runtime current at a worker's open, else on one multi-thread runtime it builds once
- Node's binding takes napi with `napi4` and `async` and runs the core on napi's runtime, settling each promise from a task on it
- Python's binding awaits the core, on the runtime the core builds, through PyO3's `experimental-async` and no `pyo3-async-runtimes`
- `experimental-async` awaited the core's channel with no second runtime, and PyO3's guide marks it in active development
- .NET's binding reaches the core through the C interface of crate `worker-c`, on the runtime the core builds
- Each language's `run` listens for `TERM` and `INT` through its own runtime and asks the core to shut down
- Cores install no signal handler, since a core listening through tokio keeps `SIGINT` from its host for the life of the process
- Each language's layer fills a send's `headers` with `traceparent` from its current span, and a consumer states none
- Handlers whose envelope holds no `traceparent` open a root span, and the core exports no span

C interface of `worker-c`:
- Each message passes as UTF-8 by pointer and length, and each answer through a callback with the caller's pointer, over an opaque handle
- No `bool` crosses it, since csbindgen marshals `bool` alone by `MarshalAs(U1)`
- Its C# is csbindgen's, written by `cargo xtask write` into `packages/dotnet/Zirbana.Worker/Native.g.cs` and compared by `check`
- No C header is written until a caller reads one
- Crate root of `worker-c` takes one `#![expect(unsafe_code, reason = ...)]`, and no other crate needs one
- .NET handlers hold one `TaskCompletionSource` per answer through `GCHandle`

Native packages:
- Each Linux module builds for gnu and for musl with `crt-static` off, since Cargo refuses a musl `cdylib` under `crt-static`
- Musl modules fail under Node on Debian, and each module runs on Debian and Alpine images of its runtime
- Each language takes five native packages: `darwin-arm64`, `linux-x64-gnu`, `linux-arm64-gnu`, `linux-x64-musl`, `linux-arm64-musl`
- `rust-toolchain.toml` and `deny.toml` name `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu` beside their other targets
- Worker wheels are one per platform, built at `abi3t-py315` and tagged `cp315-abi3.abi3t`
- One `abi3t` wheel loads under CPython 3.15 and its free-threaded build, where uv refuses an `abi3` wheel on the free-threaded one

### [11.3]-[MESSAGES]

Each message between the core and a binding is one JSON value, tagged as serde tags an enum's variants, with a payload inside as JSON the core never reads. Each runtime the core reaches holds a JSON codec, and only a binding this product generates writes a message.

| [INDEX] | [MESSAGE] | [FORM]                                                                                                             |
| :-----: | :-------- | :----------------------------------------------------------------------------------------------------------------- |
|  [01]   | Open      | `source`, `timeout` as stated text, `retry` as `{ attempts, cap }`                                                 |
|  [02]   | Poll      | `{ "lease": <bool> }`                                                                                              |
|  [03]   | Work      | `{ "work": <envelope> }`, answered only to a poll that leases                                                      |
|  [04]   | Cancel    | `{ "cancel": { id, reason } }`, `reason` being `timeout` or `shutdown`                                             |
|  [05]   | Shutdown  | `"shutdown"`, the last answer a poll returns                                                                       |
|  [06]   | Complete  | `{ id, delivery, outcome }`, `outcome` being `"completed"`, `{ "retry": { delay? } }`, `"failed"`, or `"diverged"` |
|  [07]   | Send      | `payload`, `key`, `delay`, and `headers` as text by name, no header written twice                                  |
|  [08]   | Stop      | `{ "grace": <text> }`, asking for shutdown                                                                         |
|  [09]   | Step      | `{ "step": { id, delivery, name, result? } }`                                                                      |
|  [10]   | Sleep     | `{ "sleep": { id, delivery, duration } }`                                                                          |
|  [11]   | Wait      | `{ "wait": { id, delivery, name, timeout } }`                                                                      |
|  [12]   | Emit      | `{ "emit": { queue, name, payload } }`                                                                             |
|  [13]   | Key       | `{ "key": { id, name } }`                                                                                          |

Opening:
- `source` is one key naming its kind: `{ "queue": <link> }`, `{ "stream": { "store", "url", "name", "app", "from" } }`, or `{ "schedule": { "cron", "into": <link> } }`
- Queue links are `{ "store": "memory" }` or `{ "store": "postgres", "url", "name" }`, and a schedule's `into` is a queue link
- `cron` is a field of a schedule's form and `from` of a stream's, so no opening holds a cron on a queue or a `from` on a schedule
- Stream links hold `store` as a field, so a refusal inside one names its field's path
- Cron text reads through `Cron`'s parse, and a refused expression is named at `source.schedule.cron`
- Absent `retry` fields take 5 attempts and a `cap` of 5 minutes, an absent `from` takes `start`, and an absent `grace` takes 8 seconds
- `retry` refuses `dead` and `backoff`, and a bare worker is valid
- `attempts` of `retry` runs from 1 to 2,147,483,646
- `Worker::open` takes the decoded opening by value, each store the fields of its own link, and `shutdown` takes a decoded message in place of a duration

Times:
- Every time in a message (`timeout`, `cap`, `grace`, `delay`, `duration`) is the text its writer stated
- Cores read each time with the document's grammar for a time, so no binding parses one and every language shares one grammar
- Times above zero are a type that decodes itself, refusing a time not above zero, with no fixed length, or holding a part of a microsecond

Envelope:
- Envelopes hold their id as text the store issued, the delivery their lease holds, their attempt, and their enqueued time
- Enqueued time is kept to the microsecond in every store, as PostgreSQL's `timestamptz` holds it
- Headers are text by name, and the payload is the JSON its sender wrote
- Ids are text, since a `bigint` can pass the largest whole number a JavaScript number holds exactly

Cores read messages by serde's derive:
- Records refuse no list in their place, since serde holds no attribute that refuses one and each binding's message fixtures fix its form
- Unit variants written as one key holding `null` read as that variant, as serde's derive reads them
- Internally tagged variants with no field read past every key beside their tag, a queue link's `{ "store": "memory" }` among them
- Braced variants, which would refuse those keys, trip `clippy::empty_enums` in generated code no attribute reaches

### [11.4]-[CORE_TASK]

Each opened worker takes one task of the core, which renews each running lease, cancels a handler at its `timeout`, and orders shutdown whether or not a binding polls. Each binding keeps one poll open at all times: the core answers a cancel or a shutdown to any poll and work only to one that leases, and a binding leases only while its `concurrency` has a free slot. Renewals made only inside a poll lapsed a lease under a full `concurrency`, and a poll that always leased took work no slot held.

Leases and timeouts:
- Queue leases last 30 seconds and are renewed at each half of their length while their handler runs
- No renewal falls at or after the handler's `timeout`, so a crashed process returns its work within one lease
- Work is cancelled at the instant its `timeout` ends, and is visible at the instant its delay or its lease ends
- Workers that state no `timeout` have none, and their lease is renewed while their handler runs
- Workers that state no `concurrency` run one piece at a time, since a count of processors differs between a laptop and a machine
- Renewals and completions answered `ZW001` change nothing: the core forgets that lease, and the late handler has no error to act on

Reading:
- Queue workers read at most as many messages as their `concurrency` has free, since a lease starts at its read
- After a read that returned work the task reads again at once, and after one that returned none it waits one second
- No worker listens, since `LISTEN` adds a trigger per queue and a held connection per worker

Connections:
- Each tokio runtime of a process holds one pool of at most four connections per store URL, shared by every worker and `Sender` on that URL
- Sends on one URL share one gathering task, which its first send starts
- Cores read the schema's version in `zirbana.self` before their first lease, slot, or send on a pool, and refuse a database holding another version by `Version`
- Every call is one short statement and a poll holds no connection, where a connection per piece of work multiplies against `max_connections`
- Cores open each pool from the URL a binding sends, over TLS through sqlx's `tls-rustls-aws-lc-rs` where the URL's `sslmode` asks
- Rust apps build aws-lc-sys's C, which needs a C compiler and no CMake on a stable toolchain

Store failures:
- After a store error the core rests one second before it reads again, and a failed renewal is retried then
- Polls return nothing meanwhile, running handlers continue, and a renewal failing past its lease loses that lease
- Crashed stores return their work as a crashed process does, where ending `run` would turn a store restart into a process restart
- Each task waits on one store call until the store answers it, and answers timeouts and cancels from its leases meanwhile
- No call is dropped for a due instant or a shutdown, since a dropped lease call hides its work for one lease and spends an attempt

Shutdown:
1. Cores hand out no new work from the moment shutdown is asked, and release at once each leased piece no poll took
2. Each running lease is renewed through the grace period, 8 seconds unless `run` states another
3. Each handler still running is cancelled, reason `shutdown`, and its lease released, so another reader takes that work at once
4. Polls answer `"shutdown"`, their last result

Docker sends `KILL` 10 seconds after `TERM` by default, and the cancel and release after the grace fit inside it.

`run(...)` resolves with nothing once every worker it holds shut down after `TERM` or `INT`. It rejects with the first refusal a worker cannot recover from (a missing queue, a refused privilege), naming that worker, after shutting the others down. Processes with a broken worker exit and their keeper restarts them, where running on would hide a dead worker behind a live process.

### [11.5]-[RETRY_AND_DEAD]

Outcomes of a handler:

| [INDEX] | [OUTCOME]   | [NEXT]                                                                       |
| :-----: | :---------- | :--------------------------------------------------------------------------- |
|  [01]   | `completed` | Job done, kept for its queue's `retention`                                   |
|  [02]   | `retry`     | Visible again after its delay, or dead with cause `attempts` past `attempts` |
|  [03]   | `failed`    | Dead with cause `failed`                                                     |
|  [04]   | `diverged`  | Dead with cause `diverged`, sent where a replay raised `ZW004`               |

- Retries that state no delay wait one second after a first failure, doubling with each attempt and stopping at `cap`, with no jitter
- Retries that state their delay wait that delay, above `cap` included
- `concurrency` caps the retries that reach a failing dependency at once, and Temporal and backon use the same schedule
- `attempts` counts every lease that no sleep or wait ended, a requested retry among them
- Workers that state no `retry` take 5 attempts and a `cap` of 5 minutes, and a worker writes `retry: { attempts, cap }`
- Reads whose attempt passes `attempts` hand the work to no handler and move it to its dead place in the same step, cause `attempts`
- Lapsed leases return no outcome, so the lease that counts one moves its work
- Dead work holds its cause in header `dead`, and stays readable for its queue's `retention` in every store

### [11.6]-[SCHEDULES]

`schedule(cron, { into })` enqueues into its worker's own queue, so it is correct under replicas with no knowledge of replicas:
- Cron expressions have five fields and no seconds, read in UTC
- `cron` and `into` are a schedule source's fields, and `into` takes a queue, `queue(link)` or `memory()`, never a stream or a schedule
- Schedule workers lease `into` as a queue worker does
- Lists with an empty element, as `0,,5`, are refused naming the expression
- Schedules enqueue only their newest slot at or before now, named by the slot's instant in UTC, with no catch-up of missed slots
- Stores deduplicate each slot by its row in the queue's home
- Schedules over a `memory()` queue fire inside one process alone

### [11.7]-[DURABLE_STEPS]

Steps, sleeps, and waits of a handler belong to its job, and each reaches the core as one message:
- `zirbana.step` keeps a step's first result in `zirbana.op` inside the transaction app code opens, and returns it to every replay
- Step messages without `result` answer the recorded result, and ones with `result` record it and answer the first
- `ctx.sleep(d)` records its deadline at its first call, and answers whether it passed
- Every sleep is named `sleep`, so a replay matches its kind and ordinal, and a changed duration keeps the first deadline
- `ctx.wait(name, { timeout })` takes its `timeout` by type in every language, since a wait with no deadline never ends its run
- Waits answer `{ event }`, `{ timeout }`, or none, the outcome being the event emitted at or before the deadline, else `timeout`, recorded once
- Waits and `emit(queue, name, payload)` take one advisory lock per queue and name, so no emission falls between lookup and registration
- First emissions per queue and name are kept for the queue's `retention`
- Replays meeting a step name other than their next recorded one raise `ZW004`, and the core records that run dead as `diverged`
- Renamed payment steps raise `ZW004`, where replaying one would make a second payment
- `ctx.key(name)` is `md5(<job>/key:<name>)` as a uuid, computed in the core for every store
- Handler contexts hold the job's id, delivery, and attempt

Sleeps that did not pass, and waits answering none, released the lease. Bindings abandon such a handler and send no completion: Node and .NET leave its promise or task pending, and Python cancels its task.

### [11.8]-[MEMORY_STORE]

`memory()` is the test mode and the form for a program with no backend, as Apalis, Oban, and River each offer one for tests:
- `memory()` holds operations, suspensions, waits, and events as the work schema does, with no durability
- `complete` names its work by id and delivery in every store, and in `memory()` a lapsed delivery's completion leaves the work waiting
- Cores' tasks own their memory queue, and a send is an ask on that task's channel
- Idle `memory()` workers wake on their send and at the instant their next work grows visible
- Opening a memory worker returns its `MemoryQueue` beside it, which sends and reads dead work, and a PostgreSQL worker holds no send, its database's `Sender` sending

## [12]-[IDENTITY_AND_INTEGRATIONS]

Webhooks in and out, mail, push, and payment events are integrations of the product, each one value of the definition, and no app verifies or retries one by hand. Identity and feature flags are requests an app states under `needs`, served by catalog members.

### [12.1]-[RELAY]

Relay is an environment's internet-facing process for integrations, served at `hooks.<zone>` with a database of its own. It verifies each inbound vendor event and commits it, with one outbox row per subscribing queue, in its own database before it answers, and the mover takes those rows to each queue's home as it takes any source. In an app's database the relay's role leases and completes that app's integration queues alone.

- Internet-facing processes read only rows of queues they work, and the mover holds every transfer between databases
- No app's server verifies a vendor's webhook, and no source of a worker listens for HTTP
- Vendor events are `<vendor>.events([...], { connect })`, named by the vendor's own event types (`v1.invoice.paid`)
- Events older than their vendor's retrieval window (Stripe's 30 days) go to their queue's dead place
- Relay takes Zitadel's mail and Alertmanager's alerts, and answers `hooks.<zone>/health` for the outside probe

### [12.2]-[MAIL]

`mail({ from, events })` is a private queue of its app whose one worker is the relay. `zirbana.send` writes a message in the sender's own transaction, and the relay leases each message and submits it through its member's own interface:

| [INDEX] | [MEMBER] | [SUBMITS_THROUGH]                                  | [EFFECT]                     |
| :-----: | :------- | :------------------------------------------------- | :--------------------------- |
|  [01]   | Mailpit  | `POST /api/v1/send`                                | Captures, the default member |
|  [02]   | Resend   | `POST /emails`, the send's id as `Idempotency-Key` | Delivers                     |
|  [03]   | Stalwart | SMTP submission over the private network           | Delivers                     |

- Mail requests give `STORE`, `URL`, `NAME`, `FROM`, and `TLS`, each queue homed on the PostgreSQL member as every queue is
- No app and no directory holds a mail credential or an SMTP value
- Messages are `{ to, cc, bcc, replyTo, fromName, subject, text, html, headers, attachments }`, plain JSON
- Each message's From is `<name> <<from>@<domain>>`, `<domain>` being its environment's mail domain
- Its name is the message's `fromName`, else the backend's `displayName`, else the environment's zone, else under `local` the backend's name
- `replyTo` lists addresses, and a message with none takes replies at its From, which its app owns where it lists `received`
- `headers` naming `From`, `Sender`, `Reply-To`, `To`, `Cc`, `Bcc`, `Subject`, `Date`, `Content-Type`, or `MIME-Version` are refused, since a message or the relay states each
- Message whose `fromName`, `replyTo`, or `headers` breaks its rule goes to its queue's dead place, naming the field
- Relay quotes a name holding an RFC 5322 special and encodes a name outside ASCII as RFC 2047 words
- Directory mail is sent from `noreply@<domain>` under the same name, with no Reply-To
- Bare `mail()` is valid everywhere, and `local` captures every message
- Environments with machines and no `each` whose apps hold a `mail()` are refused at planning, naming each form that delivers, until `forms` names one
- Captured verification and reset mail of a directory lets no user verify an address or reset a password, which that refusal prevents
- DigitalOcean blocks port 587 on every Droplet and no machine vendor read blocks 443: members are reached over HTTPS or the private network
- SMTP retries in an app are retries by hand, which integrations refuse

Directory mail reaches the relay through Zitadel's signed HTTP provider, which sends template data and retries a failure. The engine leaves the relay's one address out of `ZITADEL_HTTPCLIENT_DENYLIST`, and the relay renders each message's `templateData` into one template of the engine's.

### [12.3]-[MAIL_DOMAIN]

Each zone's mail domain is `mail.<zone>`, registered at the mail vendor by that zone's environment with no `label`:
- DKIM and `send.` records are written into the zone, and `_dmarc.mail` at `p=reject; adkim=s`, which RFC 9989 fits to a transactional domain
- MX is written once an app lists `received`, and the zone's apex is left as found
- Backend's mail form serves the zone's one environment with no `label`, and every `label`ed or `each` environment takes the mail form its own `forms` names, else Mailpit
- Mail is the one category whose form is a sending identity: a domain, its reputation, its vendor's suppression list, and its account's limits
- Its messages reach people outside the company and are never recalled, so no environment inherits another's identity or spends its limits
- `label`ed environments other than an `each` one with machines name a sending form in their own `forms`
- `label`ed environments send from `mail-<label>.<zone>`, since a capture on their machines meets the refusal of a capturing form
- Copies of an `each` environment send and receive as `<from>+pr-<number>@<domain>` under every form, an RFC 5233 subaddress of their environment's domain
- Sending keys are scoped to their domain and held by the relay alone

Received mail belongs to one app:
- Each address `<from>@mail.<zone>` belongs to the one app whose `mail()` holds that `from` and lists `received`
- Apps that claim one received address together are refused at check
- Mail to an address no app owns is counted and dropped
- Resend catches every address of a receiving domain and sends metadata alone, so the relay fetches body and attachments with a full-access key
- Attachments of up to 1 MiB enter the owner's queue inline
- Larger attachments go into a bucket of the relay's own at the backend's object storage form, each event holding a link signed for seven days
- Seven days is the longest an S3 signature holds, where Resend's own links last an hour

### [12.4]-[IDENTITY]

Identity is a category an app asks for, served by Zitadel, its image pinned by digest and serving on 8080, each app taking a project and its clients. Each identity request states the protocol role its app holds:

| [INDEX] | [REQUEST]                           | [ROLE]                             | [ADDS]                                                   |
| :-----: | :---------------------------------- | :--------------------------------- | :------------------------------------------------------- |
|  [01]   | `identity()`                        | Resource server that checks tokens | `ISSUER`, `DISCOVERY_URL`, `JWKS_URL`, `AUDIENCE`, `TLS` |
|  [02]   | `identity({ callback })`, a process | Confidential sign-in client        | `CLIENT_ID`, `CLIENT_SECRET`, `CALLBACK`, `SCOPES`       |
|  [03]   | `identity({ callback })`, `files`   | Public sign-in client with PKCE    | `CLIENT_ID`, `CALLBACK`                                  |
|  [04]   | `identity({ native: [...] })`       | Native client of listed redirects  | None                                                     |

- `AUDIENCE` is the app's project, and every role a request states sits in that one project
- `SCOPES` holds `openid`, `profile`, `email`, and `urn:zitadel:iam:org:project:id:<id>:aud` of each identity-holding app whose process it names
- User tokens from one app hold no audience of another project without that scope
- Apps that sign no one in take a project for their audience and no client, since a client with no served redirect is a second meaning
- `native` redirects meet the redirect rule, as Zitadel refuses a native client's `http` redirect to a host other than `localhost` or a loopback
- Client kinds are protocol roles, and public clients hold no secret, so a `files` app is the one case where a base decides
- Directory values sit on `instance(identity, 'main', { logins, organizations, of })`, `logins` defaulting to `passkey` and `password`
- Directory hosts are routes whose target is `identity` passed uncalled
- Passkey prompts and authenticator apps show the name mail shows, set as Zitadel's `WebAuthNName` and OTP `Issuer`, which default to `ZITADEL`

### [12.5]-[FEATURE_FLAGS]

Feature flags are a request `flags()` under `needs`, served by flagd, the category's default member, over OFREP:
- Flag values are `set` rows of the environment
- Apps read each flag through their language's OpenFeature provider, and no flag service's address enters their code
- OpenFeature holds a provider in each language an app is written in

## [13]-[OBSERVATION]

Telemetry is a category every environment holds with no row: every app, part, and machine reports, and no consumer writes a collector file, a dashboard, or an alert rule.

### [13.1]-[TELEMETRY_INSTANCE]

Each environment holds one Collector on each machine and one telemetry instance:

| [INDEX] | [COMPONENT]     | [RUNS]                                             | [SERVES]                                                         |
| :-----: | :-------------- | :------------------------------------------------- | :--------------------------------------------------------------- |
|  [01]   | Collector       | One per machine                                    | OTLP from apps, logs, host and member signals, route probes      |
|  [02]   | VictoriaMetrics | Telemetry instance                                 | Metrics, and the Prometheus query API every rule and panel reads |
|  [03]   | VictoriaLogs    | Telemetry instance                                 | Logs                                                             |
|  [04]   | VictoriaTraces  | Telemetry instance                                 | Traces                                                           |
|  [05]   | `vmalert`       | Telemetry instance                                 | One evaluator of every rule of its environment                   |
|  [06]   | Alertmanager    | Telemetry instance                                 | Groups, silences, and inhibitions, sending to the relay          |
|  [07]   | Grafana         | On demand, `expiring('1h', { renew: 'activity' })` | Dashboards                                                       |

- Telemetry takes one store per signal and ClickHouse holds none: the Victoria stores idle together at a tenth of one ClickHouse's memory
- Telemetry instances sit on a project of their machine's store filesystem, placed by derived placement or by `place(telemetry, { on })`
- Moves of a telemetry instance copy its project's folder while the Collectors' queues hold their records
- Under `scheduling: 'cluster'` each store stays one server on one node, since a store's cluster form is a choice of replication and query
- Each store takes a basic-auth credential from the secret store
- Collectors of every machine reach the stores by name over the tailnet
- No network of the instance's own exists, since the tailnet's subnet route reaches every container of a machine and isolates nothing
- `grafana.cloud()` in `forms` takes a vendor's stores and viewer under the same rules, naming, and dashboards

### [13.2]-[DISK]

Each telemetry instance takes a project of its machine's store filesystem, limited to a quarter of its machine's disk and at least 4 GiB, all of a machine that holds nothing else, raised as the machine grows. Store percentages and floors read their project's limit as their filesystem, and a write past it is refused while every other project and the root filesystem stay unchanged.

- VictoriaLogs and VictoriaTraces take `-retention.maxDiskSpaceUsageBytes` of a share of that filesystem
- VictoriaMetrics takes a `-retentionPeriod` derived at each apply from its share and its measured growth
- `-storage.minFreeDiskSpaceBytes` is VictoriaMetrics's floor, and a derived rule fires on the days its share has left
- Each Collector's queue and each container's log take a bounded share of their machine's disk
- `plan` prints each share and each signal's days at the present rate

### [13.3]-[LOCAL]

On `local` the Collector, the stores, and `vmalert` are development parts of the session:
- `up` or `exec` starts them beside the session's parts, and session end removes them with their volumes kept
- They sit on a project of 1 GiB of the guest's store filesystem
- `vmalert` starts with `-notifier.blackhole` and notifies nobody, since it refuses to start with alerting rules and no notifier
- `vmalert` evaluates one rule file alike in every environment
- Grafana is `expiring('1h', { renew: 'activity' })`, started by `connect telemetry` or an MCP read, its image pulled at that first start

### [13.4]-[COLLECTOR]

Collector is a distribution the catalog builds with `ocb` and publishes as an image pinned by digest. Its manifest holds the `otlp`, `host_metrics`, `docker_stats`, `journald`, `file_log`, `http_check`, `postgresql`, `redis`, `prometheus`, and `sql_query` receivers, the `memory_limiter`, `filter`, `transform`, `resource`, and `delta_to_cumulative` processors, the `count` connector, the `otlp_http` exporter, and the `file_storage` extension. Built distributions idle at about half the anonymous memory of the contrib image, and contrib publishes no index tag for 0.166.0.

- It runs as one container per machine with the host's root read-only, Docker's socket, and the host's `journalctl` run through `root_path`
- Apps reach it on 4318, and it publishes no host port
- Under `scheduling: 'cluster'` it is a DaemonSet
- Its memory limit is a base and each served process's SDK bound, and a machine that cannot hold it is refused at planning
- Its limit holds every served bound, since a memory limiter refusing at its limit refused producers that caused none

Logs travel by file. Each container's log driver is `json-file` with `max-size` 50 MB and `max-file` 5 as defaults of a log field of the container, `tag` `{{.Name}}`, and `labels` `zirbana.project,zirbana.name`. Each Collector reads `/var/lib/docker/containers` through `file_log`'s `container` operator with `add_metadata_from_filepath: false`, its own container excluded, only containers labelled with its backend kept, `retry_on_failure` on, and its offsets in `file_storage`; under a cluster it reads `/var/log/pods` alike.

- Each exporter holds a persistent sending queue in `file_storage`, retried with no deadline
- Derived rules mark each interval an exporter's queue refused
- Every line arrived once through a store outage and a kill of the Collector in this form
- Full queues with the receiver's retry off lose records, and Alloy on Docker's API lost or repeated lines

### [13.5]-[APP_SIGNALS]

Engine sets OpenTelemetry's own variables in every app process, beside the `ZIRBANA_` variables that name connection values and settings alone:

| [INDEX] | [VARIABLE]                          | [VALUE]                                 |
| :-----: | :---------------------------------- | :-------------------------------------- |
|  [01]   | `OTEL_EXPORTER_OTLP_ENDPOINT`       | Its machine's Collector                 |
|  [02]   | `OTEL_EXPORTER_OTLP_PROTOCOL`       | `http/protobuf`                         |
|  [03]   | `OTEL_LOGS_EXPORTER`                | `none`                                  |
|  [04]   | `OTEL_ATTRIBUTE_VALUE_LENGTH_LIMIT` | `32768`                                 |
|  [05]   | `OTEL_SPAN_ATTRIBUTE_COUNT_LIMIT`   | `64`                                    |
|  [06]   | `OTEL_SPAN_EVENT_COUNT_LIMIT`       | `16`                                    |
|  [07]   | `OTEL_EVENT_ATTRIBUTE_COUNT_LIMIT`  | `16`                                    |
|  [08]   | `OTEL_PYTHON_LOG_CORRELATION`       | `true`, for `python` alone              |
|  [09]   | `OTEL_NODE_RESOURCE_DETECTORS`      | `env,host,os,process`, for `node` alone |
|  [10]   | `OTEL_SERVICE_NAME`                 | App's name                              |
|  [11]   | `OTEL_RESOURCE_ATTRIBUTES`          | Resource attributes below               |

- Resource attributes: `service.namespace`, `deployment.environment.name`, `service.instance.id`, `service.version`, and `zirbana.process`
- `service.namespace` is the backend, `service.instance.id` the container's or pod's name, and `service.version` the release
- Containers whose `env` states an `OTEL_` name take their own value in place of the engine's
- No SDK reads a prefix, and some SDKs default to gRPC
- Replicas stay apart by `service.instance.id`, and a span's size is unbounded by default
- Values capped at 4 KiB cut a Python stack's last frame, the frame that names its fault

Each base copies the OpenTelemetry Operator's auto-instrumentation layer for `node`, `python`, and `dotnet` into each image and sets its variables, and leaves it out where the app's lockfile names that language's SDK:
- Node takes `--import` of `import-in-the-middle`'s `register-hooks.mjs` before the layer's `register.mjs`, and `--enable-source-maps`
- Source maps give an exception's group its frame in the app's own source
- Python packages of the layer are resolved per app against its lockfile, with only `sitecustomize` ahead of site-packages
- Under `exec` of `local` the engine keeps each layer for this computer's platform in a folder of its own and sets the same variables

### [13.6]-[MEMBER_SIGNALS]

Each catalog member states its telemetry, since no member but Traefik exposes OTLP and each receiver is the contrib component for its protocol:

| [INDEX] | [MEMBER]     | [GRANTS]                                | [READ_BY]               |
| :-----: | :----------- | :-------------------------------------- | :---------------------- |
|  [01]   | PostgreSQL   | Role with `pg_monitor`                  | `postgresql` receiver   |
|  [02]   | PgBouncer    | `stats_users` entry                     | `pgbouncer_exporter`    |
|  [03]   | Valkey       | ACL user allowed `info` alone           | `redis` receiver        |
|  [04]   | SeaweedFS    | `-metricsPort`, publishing no host port | `prometheus` receiver   |
|  [05]   | Traefik      | OTLP metrics and traces                 | Its machine's Collector |
|  [06]   | Queue tables | None                                    | `sql_query` receiver    |

### [13.7]-[ALERTS]

Each app's `alerts` is a record of `alert(when, { by, severity })`, `when` one condition or a list that all hold, `by` grouping every condition alike, and `severity` `'issue'` by default or `'page'`. Each condition reads one OpenTelemetry instrument with `where`:

| [INDEX] | [CONDITION]  | [READS]                  | [FIELDS]                   |
| :-----: | :----------- | :----------------------- | :------------------------- |
|  [01]   | `count`      | Counter                  | `over`, `above` or `below` |
|  [02]   | `ratio`      | Counter                  | `over`, `above` or `below` |
|  [03]   | `percentile` | Histogram                | `over`, `above` or `below` |
|  [04]   | `current`    | Gauge or up-down counter | `for`, `above` or `below`  |
|  [05]   | `absent`     | Any instrument           | `over`                     |

- Every rule the engine derives is a condition of the same set
- Engine renders each condition into PromQL over Prometheus naming with suffixes, matching an instrument's name with an optional unit suffix
- VictoriaMetrics and a hosted store take one naming and one promotion list, and one rule file returns equal alerts and labels on each
- Promotion lists hold `service.instance.id` and `zirbana.process` and leave out `service.version`
- Hosted Mimir stores set created-timestamp zero ingestion, without which a new series' `count` differs from VictoriaMetrics's
- `above` and `below` alone cannot state a composite rule, which a list of conditions states

Every alert of either severity reaches the relay from Alertmanager. The relay commits it by fingerprint and start time, and opens, assigns, comments on, closes, and reopens one issue per Alertmanager group in the definition's repository through the backend's GitHub App, retrying GitHub from its table. `oncall` of an environment lists destinations, each a vendor module's value (`pagerduty.service`), which receive alerts of severity `page` beside the issue.

- Issues are one destination, while incident state is Alertmanager's notification log and the relay's table
- Closed issues whose alert still fires set a silence until it resolves, and no closed issue reopens on that alert
- Derived inhibitions mute the rules a part or machine outage implies, and one outage opens one issue
- Watchdog rules' heartbeat answers the relay's `hooks.<zone>/health`, which the outside probe reads, and a dead evaluator is seen
- Issues on a public repository hold no stack, message, or label value

### [13.8]-[PROBES]

Every route is probed every 30 s from every machine's Collector, and from outside its environment:

| [INDEX] | [ZONE]        | [OUTSIDE_PROBE]                                          | [INTERVAL]                   |
| :-----: | :------------ | :------------------------------------------------------- | :--------------------------- |
|  [01]   | At Cloudflare | One Cloudflare Worker per backend on a cron trigger      | Each minute                  |
|  [02]   | Elsewhere     | Scheduled job of the generated workflow on `ubuntu-slim` | 5 minutes public, 30 private |

- Workers probe at most 40 routes an invocation and the rest in turn, their state in one Workers KV key written on a change
- Sixth backends on one Cloudflare account are refused, since an account holds 5 cron triggers
- Each Worker invocation allows 50 subrequests and 6 connections
- Each probe reports a change of state alone, opening or closing an issue through the GitHub App's installation token
- Each probe also reads the relay's `hooks.<zone>/health`, the Watchdog's heartbeat
- GitHub disables a public repository's scheduled workflow after 60 days with no activity, and a disabled workflow runs none of its jobs
- In a public repository the relay enables the probe's workflow again by `PUT /repos/{owner}/{repo}/actions/workflows/{id}/enable`
- `plan` prints each route's interval and the Actions minutes its probe spends

### [13.9]-[EXCEPTIONS]

Each exception's group is a hash of service, `exception.type`, and the top frame of app code, function and file. A `transform` processor writes it on each exception span event and each log record holding `exception.type`, from its stack by per-base frame patterns, and on the span too; a Python stack is read from its end. The `count` connector counts events by type and group with the producer's resource, and `delta_to_cumulative` keeps that count cumulative with no `max_streams`.

- Groups first seen fire a rule
- Relay writes a representative event's stack, trace id, and first and last time into the group's issue
- Issues of a public repository hold no stack
- No Sentry protocol enters
- `exceptions` connector defaults made a series per message and merged replicas, where a group by frame gives one per fault and replica

### [13.10]-[DASHBOARDS]

Grafana reads files the engine writes under `/etc/grafana/provisioning`: datasources of the stores with their credentials, and one dashboard per environment, app, part member, and machine.
- Unused bundled datasource plugins are disabled, which takes Grafana's idle memory under half
- VictoriaLogs's plugin is baked into Grafana's pinned image
- Grafana evaluates no rule
- In every environment Grafana runs `expiring('1h', { renew: 'activity' })`, started by `connect telemetry` or an MCP read
- Starts on its kept volume answer within a second
- Under `grafana.cloud()` the same dashboards are written through Grafana's HTTP API

### [13.11]-[READING]

One observation interface serves the CLI and the MCP: logs of a name with follow, a named panel as numbers, slow traces of a route, firing alerts, exception groups, retention left, and dashboards.
- Each capability is implemented per form in its store's own query language
- `zirbana logs <name>` and `zirbana connect telemetry` read through it
- Vendor forms are offered only once they implement every capability, since a form missing one leaves a command reading a store that is gone

### [13.12]-[ENGINE_RECORDS]

Every act of the engine writes its record to the store before it changes anything. It exports that record with its warnings and errors as OTLP log records, its act's id as `trace_id`, to the environment's Collector once one answers, at that act's end or at a later act's start, marking each record delivered.

- Export waits for a Collector's answer, since the first `apply` creates the Collector that would receive its own report
- Engine encodes `opentelemetry-proto`'s log messages with `prost` and posts them over `hyper`
- `opentelemetry-otlp` fails the dependency bans on a second `rand`, while `opentelemetry-proto`'s messages pass them
- Engine writes no span until `opentelemetry_sdk` takes `rand` 0.10

## [14]-[INSTANCES_AND_PLACEMENT]

Every instance is one running part in one environment, and placement decides which machine or vendor holds each instance, process, container, and daemon.

### [14.1]-[INSTANCES]

Apps request a share of an instance (a database on a server, a bucket in a store, a key prefix in a cache), never a server:
- Environments own instances, and an instance outlives every app that takes a share of it
- First request for a category in an environment derives one instance per category and member there, shared by every app, and no row states it
- `kv()` requests take a Valkey server of their own, which no other request shares, while every app's `cache()` shares one server
- Queue homes and stream logs are databases on the environment's PostgreSQL instance, and neither has a server of its own
- Queues where no app requests a database still derive that PostgreSQL instance, their home a database of the queue's own
- Beside the instance serving apps' requests, the directory and the relay each hold a PostgreSQL instance of their own, each named `<holder>-<derived name>`, as `identity-main` and `relay-main`

Derived instances are named by their category alone, so a member or form the catalog adds renames no running instance or volume, and PostgreSQL's is `main`:

| [INDEX] | [CATEGORY]          | [INSTANCE]                                 |
| :-----: | :------------------ | :----------------------------------------- |
|  [01]   | Relational database | `main`, homes and logs among its databases |
|  [02]   | Object storage      | `object-storage`                           |
|  [03]   | Cache               | `cache`                                    |
|  [04]   | Key-value           | `key-value`, a server per `kv()`           |
|  [05]   | Reverse proxy       | `reverse-proxy`                            |
|  [06]   | Identity            | `identity`                                 |

- Every other category's instance takes its category's word, since one environment holds one member of a category
- Under `local` an instance's kept volume takes its container's name, `zirbana.<backend>.local.<instance>`, which a second `up` finds again

Instances a writer states replace the derived one for their member in that environment:
- `instance(part, name, {...})` names its part by a request builder passed uncalled, printed as that builder's word (`postgres`, `cache`)
- It serves that category with the member `members` names, or the catalog's default
- Category word keeps Valkey's cache and key-value instances apart, and no member builder takes the name `postgres`
- App rows state no instance class: a dedicated instance is a second instance of one member whose `serves` names that app
- Check refuses one instance identity stated twice in an environment

### [14.2]-[SERVES]

Only a second instance of one member states `serves`, which takes the shares it holds from the first:
- `serves` holds each app as its identity and each named request as the value `needs` prints for it, since a named request has no identity
- `serves` naming a queue is refused at planning as `Homed`, since a queue's home follows the app that receives it and is no placement
- Second instances of one member that state no `serves` are refused at planning, naming the instance and `serves`
- Shares that more than one instance's `serves` take alike are refused as `Duplicate` of that share by each, since each has no one instance to land on
- Instances naming a shared request take it before one naming an app that passes it
- `serves` entries naming an app that `apps` leaves out of their environment are refused at check

### [14.3]-[PLACE_ROWS]

`place(thing, { on, replicas })` is the one placement word, for every thing an environment runs:
- `thing` is a process, a container, a daemon, an instance value, or a part's builder passed uncalled for the environment's derived instance
- `postgres` passed uncalled places `main`, the instance serving apps, and the directory's `identity-main` and the relay's `relay-main` take their own rows
- `on` is a hard constraint: a machine, a list of machines, or a hosted form value of the thing's category
- `replicas` is the total copies of its thing, placed over the machines `on` names, or over every machine of its environment where it names none
- `replicas` of a stateful instance is its primary and its standbys
- Rows stating neither `on` nor `replicas` run one copy on every machine of their environment, so a machine row adds a copy with no edit
- Rows stating `on` alone run one copy on each machine they name, so `on` narrows the machines that count
- Apps name no machine, and only a row of their environment places their process, which prints as its app's identity and its name

Counts beside a list made a fourth machine edit both `machines` and `replicas`, where Uncloud runs a `global` service once on each eligible machine and Kamal a role once on each host its `servers` lists. A row that places nothing would be a placement no writer sees, as Nomad's `distinct_hosts` fails one.

Check refuses each of these at its row:

| [INDEX] | [REFUSED]                                                  | [AS]               |
| :-----: | :--------------------------------------------------------- | :----------------- |
|  [01]   | `on` naming a machine outside its environment's `machines` | Unresolved machine |
|  [02]   | `on` naming a form outside its thing's category            | Unhonored `on`     |
|  [03]   | Thing its environment does not hold                        | Unresolved thing   |
|  [04]   | More than one row placing one thing                        | Duplicate row      |

- `on` is a hard constraint under both values of `scheduling`, a node selector under `'cluster'`
- `on` is never a preference, since a plan cannot say whether reality matches one
- Every peer with placement uses a hard constraint: Incus `--target`, Uncloud's machine list, and CloudNativePG's node selector
- Form values under `on` move one instance, so moving one database can be told from moving every instance of its category
- Changing the machine or form of a stateful instance is a move the plan derives, shows, and carries out after the merge

### [14.4]-[DERIVED_PLACEMENT]

Where no `place` row constrains a thing, the engine places it on a machine whose allocatable memory, CPUs, GPUs, and disk hold what it needs:
- Allocatable memory, CPUs, and GPUs are a machine's plan's, or an owned machine's read at its first apply, less the measured baseline
- Allocatable disk is a machine's plan's, or an owned machine's read at each apply, less the measured baseline and its root filesystem's keep
- Thing's disk is never stated, and counts the need section 14.5 derives
- Things stating no memory, CPUs, or GPUs count zero of each
- Stateful instances stay on their volume's machine, and a new one takes the machine with most free memory, then the first by name
- Process replicas stay where they run, and spread over locations before machines
- New replicas take the machine with fewest of that process, then fewest things in all, then the first by name
- Lowered counts remove the replica of the machine holding most of that process, then the last by name
- Each placement is recorded at the apply that makes it and read back as a value, so a later machine or engine release moves nothing running
- Placement records what each thing reserves of its machine, and a part's memory budget is its share of what remains
- Under `local` this computer is the one machine, its allocatable memory the `MemTotal` its Docker endpoint reports
- Each part's operating limits derive from its memory budget, so placement's record sizes them on every form the engine runs
- Environments can hold no machine, and the resolver refuses each app process or self-hosted part it would place there

Under `'cluster'` the engine writes the same decisions for the scheduler:
- Each pod takes the requests of its thing's memory, CPUs, and GPUs, and of its process's measured writes as ephemeral storage
- `topologySpreadConstraints` of `maxSkew: 1`, `DoNotSchedule`, and `nodeTaintsPolicy: Honor` spread replicas over hostname and its location label
- Stateful instances take a node selector for their recorded machine
- `controller.kubernetes.io/pod-deletion-cost` follows the lowered-count order above
- Engine records each pod's node
- Rows of neither `on` nor `replicas` are a DaemonSet, one copy per node

`NodeResourcesFit` reads allocatable capacity and requests, and Kubernetes's default spread constraints are soft with skews of 3 and 5. An unset `nodeTaintsPolicy` counts a lost node as a domain and holds an evicted replica pending. Every scheduler peer pins state to its volume, and Swarm filters by resources, then orders by tasks.

### [14.5]-[DISK]

Each machine holds one store filesystem, and each stateful instance on it keeps its data in a folder of its own under a project limit:
- Store filesystem is XFS in a file allocated whole on the disk holding Docker's or K3s's data, on a loop device with direct I/O
- It is mounted at `/var/lib/zirbana/store` with `prjquota`
- Each instance's folder is `/var/lib/zirbana/store/<instance>`, its project id recorded at its first apply
- XFS reports a folder's project limit as the size and free space of its filesystem, and refuses a write past it with `ENOSPC` to every user, root included
- Mounted root filesystem takes no project quota, so the store filesystem is a file on it
- PostgreSQL's `stat --file-system`, SeaweedFS's `-volume.max=0`, and each Victoria store's floor read their own project's limit
- Instance at its limit refuses its own writes alone
- PostgreSQL at its limit stops with a `PANIC` on its WAL, and starts again with every committed row once its limit rises

Disk each thing needs, none of it stated:

| [INDEX] | [THING]                 | [NEEDS]                                                                                    |
| :-----: | :---------------------- | :----------------------------------------------------------------------------------------- |
|  [01]   | PostgreSQL instance     | Its use, and `max_wal_size`                                                                |
|  [02]   | Object storage instance | Its use, and one SeaweedFS volume of `-master.volumeSizeLimitMB`                           |
|  [03]   | Key-value Valkey        | Its `maxmemory` times 3: a base, growth to `auto-aof-rewrite-percentage` 100, a new base   |
|  [04]   | Cache Valkey            | Its ACL file                                                                               |
|  [05]   | Telemetry instance      | Quarter of its machine's disk and at least 4 GiB, all of a machine that holds nothing else |
|  [06]   | Process replica         | Its image where its machine lacks it, and its process's measured writes                    |
|  [07]   | Container               | Its image, its log's `maxSize` times `maxFiles`, and its measured writes                   |

- Root filesystem keeps the measured baseline, the images of the releases `tend` keeps, and each Collector's queue share
- It keeps each container's log bound and measured writes too
- Under `'cluster'` it also keeps the kubelet's `imagefs.available` threshold of 15 percent, below which the kubelet evicts pods
- BuildKit's cache keeps its own policy, which prunes to hold a fifth of its disk free
- New stateful instance needs its fixed need free beyond the root filesystem's keep and every project's use and headroom
- Moved instance needs its source's use and headroom on its target

`tend` holds each limit at each run:
- It reads each project's use and keeps the readings of 3 days
- Growing instance's headroom is its fixed need and the largest rise of its use between consecutive runs in those days
- Growing instance's limit is the store filesystem less every other project's use and headroom, so free space serves whichever grows
- Fixed instance's limit is its need
- It grows the store filesystem online by `fallocate`, `losetup -c`, and `xfs_growfs` to hold every use and headroom, never into the root filesystem's keep, and never shrinks it
- It exports each project's use and limit to its machine's Collector
- Derived rule fires when a machine's disk left holds fewer than 3 days of its instances' measured growth
- `plan` prints each instance's use, limit, and days left, and refuses by name a machine whose disk cannot hold its keep and its fixed needs

Under `'cluster'` each instance's folder is a `local` PersistentVolume with node affinity to its recorded node and its limit as capacity, since K3s's local-path provisioner ignores a claim's capacity. A hosted form holds no project, and `plan` prints the size its vendor reports. The engine's guest holds a store filesystem as a machine does, each development part's kept volume a project of it, and fixtures keep anonymous volumes on its root filesystem.

RDS grows a database's storage when a tenth is free for five minutes, CloudNativePG and every volume claim state a size, and Docker bounds a container's writes only on XFS with `pquota`. A store sharing one disk with another fails with it, and a size per instance is a guess every company would rewrite as it grows.

## [15]-[NETWORK]

Machines of a backend share one private network, containers on them reach each other at their own addresses, services answer at fixed names under `internal`, and public traffic enters through a reverse proxy on every machine.

### [15.1]-[TAILNET]

Backends with machines state their private network as one value, `network: tailscale.tailnet()`, printed as `"tailscale.tailnet"`:
- It names the tailnet its Tailscale credential owns, and the engine never creates one, since no Tailscale resource creates a tailnet
- Every machine, and every CI job that reaches a machine, joins that tailnet, so a second machine adds no row
- Environments with machines in a backend with no `network` are refused at check, naming their `machines`
- Each machine runs `tailscaled` in kernel TUN mode in its baseline, joined by an auth key, since userspace mode routes no subnet
- CI joins by Tailscale's workload identity federation through `tailscale/github-action`, running `tailscaled` in kernel mode under CI's tag
- Each person's computer joins as that person's device, and the engine drives no `tailscaled` of its own
- Operators and CI reach a machine by Tailscale SSH rules of the tailnet's policy: `accept` for CI's tag, `check` for a person
- Processes name a calling machine by Tailscale's `WhoIs` of its node

Each environment's container ranges are drawn from `10.192.0.0/10`, with no overlap across every backend joining the tailnet:

| [INDEX] | [RANGE]       | [SIZE]                     | [HELD]                                           |
| :-----: | :------------ | :------------------------- | :----------------------------------------------- |
|  [01]   | Machine range | `/24` per machine          | Under `'machine'`                                |
|  [02]   | Cluster range | One aligned `/18` at start | Under `'cluster'`, holding each node's pod `/24` |
|  [03]   | Service range | One `/24`                  | Under `'cluster'`                                |

- Draws skip each range the tailnet already routes and each range a machine's interfaces hold
- Cluster ranges are sized at their start, since K3s refuses a node past a range fixed at start
- Both sets stay held while a move between values of `scheduling` runs
- Each K3s node advertises its Docker and pod `/24`s together through K3s's `PostStartupCommand`
- K3s's Tailscale backend replaces a node's advertised list, so a node naming its pod range alone would drop its Docker range
- Tailnet policy is the one ledger of ranges: an environment's ranges are its `autoApprovers.routes` entry, read before each draw

Engine writes tailnet policy itself, at the tailnet's scope:
- Each write is `POST /tailnet/{tailnet}/acl` with `If-Match` on the `ETag` it read, so no range goes to more than one backend
- Engine tags are `tag:<backend>-<environment>`
- Engine changes only `tagOwners`, `grants`, `autoApprovers`, and `ssh` entries naming its tags, and keeps every other entry
- Rules of a person granting an engine tag are refused at planning
- `tailscale_acl` does not enter, since it owns a tailnet's whole policy file

### [15.2]-[CONTAINER_NETWORK]

Each machine holds one Docker bridge network per environment, on that machine's `/24`:

| [INDEX] | [OPTION]                                            | [VALUE]      | [EFFECT]                               |
| :-----: | :-------------------------------------------------- | :----------- | :------------------------------------- |
|  [01]   | `com.docker.network.bridge.enable_ip_masquerade`    | `false`      | Peers see a caller's container address |
|  [02]   | `com.docker.network.bridge.trusted_host_interfaces` | `tailscale0` | Tailnet reaches unpublished ports      |
|  [03]   | `com.docker.network.driver.mtu`                     | `1280`       | Packets fit `tailscale0`, of MTU 1280  |

Baseline unit `zirbana-network`, ordered `Before=docker.service`, writes that bridge's rules:
- `DOCKER-USER` holds a rule accepting traffic from `tailscale0` to the bridge, without which a peer's connection times out
- Engine's own masquerade chain returns for `10.192.0.0/10` and masquerades all other traffic, so containers reach the internet
- Docker restores containers inside its own start, before any later unit runs
- Each machine's network is a prerequisite each container's start waits on, never a unit after Docker

Containers publish no host port on a machine:
- Parts reached from another machine are reached at their container address over the tailnet
- Ports on `0.0.0.0` bypass ufw, and no part is exposed on a public address
- Each machine's proxy reaches an app process over the environment's network: by alias on its machine, by container address elsewhere
- Each container holds its own address, so Valkey servers sharing one data machine each listen on 6379
- New replicas start beside the old with no published port, so a release meets no port its predecessor holds
- Port 443 and each `{ tcp }` route's port are the only host ports a machine's containers publish, on machines with a public address serving a self-hosted host
- Holders sharing one host port on one machine are refused at planning as a duplicate of that port by each, a proxy named by its machine

### [15.3]-[SERVICE_ADDRESSES]

Each `needs` key keeps one identity and one property list under every form, and its values are the resolved form's:

| [INDEX] | [NAMED]       | [HOST]                     | [MACHINE_ANSWER]           | [CLUSTER] | [HOSTED_FORM]     |
| :-----: | :------------ | :------------------------- | :------------------------- | :-------- | :---------------- |
|  [01]   | Part instance | `<instance>.part.internal` | Its address, by CoreDNS    | Service   | Vendor's own host |
|  [02]   | App process   | `<process>.<app>.internal` | Caller's proxy, by CoreDNS | Service   | None              |

- ICANN reserves `internal` for private use, so no public name meets one of these
- Each machine runs CoreDNS, which answers every name under `internal`
- Every container takes its machine's CoreDNS, search `internal`, and `ndots:1` from its first create, so no release recreates it for them
- Parts keep one host name across forms, since PostgreSQL's `verify-full` compares a requested host with its certificate
- Apps name another app's process by a `needs` key holding that process's reference, and receive `HOST` and `PORT` with no `URL`
- `PORT` is that process's `port`, where the proxy answers and routes by host
- Under `local`, `HOST` is `127.0.0.1` and `PORT` that process's `port`
- Calls between apps to an HTTP port are routed by host, and to a `{ tcp }` port by that port on the caller's proxy
- `{ tcp }` ports of one number in one environment are refused as a duplicate of that port
- Changed values release each process holding them, which `plan` names

Calls to another app's process pass through the caller's machine's proxy:
- Proxies route each by host over every ready replica of the caller's location, and fail over to every replica
- DNS answers balance nothing: glibc sorts answers by RFC 6724, and a tailnet peer's state says nothing of readiness
- Each machine's proxy is its one resident checker of readiness
- Under `'cluster'` a name is a Service with `trafficDistribution: PreferSameZone` over the location label, GA since Kubernetes 1.35
- Nodes preferring their own replica would put a whole node's load on one copy, which a zone preference avoids

### [15.4]-[REVERSE_PROXY]

Reverse proxy members are Traefik, the default and built first, and nginx:
- Instances take public traffic, end TLS, and forward each request to an app
- Under `'machine'` every machine of an environment runs one instance over every replica of each process it serves
- Environments holding no route and no self-hosted object storage instance run no instance
- Each instance serves each route landing on its machine and each process another app names
- Under `'cluster'` one Gateway API implementation serves an environment: Traefik's Kubernetes Gateway provider, or NGINX Gateway Fabric
- Sites are shares of an instance, as databases are shares of a server
- Machines are capacity under an instance, and a change of member changes one catalog member and no app row
- Load balancing is a setting of a member, never a row an app requests
- Static sites run as file-server containers under every member, and an app built from a folder of files is routed as any app
- Response caching is one `responseCache` value (`{ ttl }`) of a member, outside the first build
- Traefik's response cache is the Souin plugin behind `experimental`, and its own HTTP cache middleware is Traefik Enterprise's

Engine configures each proxy through files it writes, never through container labels:
- Labels are fixed for a container's life, so a route changed in labels recreates its app
- Label providers see no process placed on another machine
- Traefik reads the engine's files through its file provider with no restart, and nginx reloads a generated `server` block
- Each environment's reverse proxy fronts its object storage instance, `local` included, and sets `If-None-Match: *` on every write to a locked bucket
- Each front takes an entry point at its container port, with `sanitizePath` off and no read timeout
- Traefik's path sanitizing rewrote keys holding `//`, `/./`, or `/../`, and its 60 s read timeout ends a longer upload
- `fronts.toml` holds per front a router of every path, and above it a router of every `PUT` and `POST` that sets the header
- Each front's service is one server at its alias and port
- It is uploaded before the proxy's first start, since a provider folder absent at start is never read again
- Traefik's form is one unit ready by `{ http: ':8080/ping' }`, reading `/etc/traefik/dynamic` with no provider throttle and no release check, both on by default
- `buckets.toml` holds one router per unlocked bucket, at `/<bucket>` and under `/<bucket>/`, above both
- Routers of a front are `<front>` and `<front>_writes`, and a bucket's `<front>_bucket_<bucket>`, so no bucket's spelling names another router
- Files after a proxy's first start are staged beside their path, then moved into place by an exec of `mv -f`
- Docker's archive upload removes a file before writing it, and Traefik reloads on each event
- In place, 607 of 15,327 overwrites of an unlocked bucket failed, and none by rename

Each process is one service of a proxy over every replica, by container address:

| [INDEX] | [SETTING]       | [VALUE]                                                                                         |
| :-----: | :-------------- | :---------------------------------------------------------------------------------------------- |
|  [01]   | Active check    | Process's `keep.ready.http`, every 2 s with a 1 s timeout, where stated                         |
|  [02]   | Passive check   | Always                                                                                          |
|  [03]   | Dial timeout    | 1 s                                                                                             |
|  [04]   | Retry           | On 502 and 504, for idempotent methods                                                          |
|  [05]   | Failover        | From its location's replicas to every replica                                                   |
|  [06]   | Entrypoints     | 443 and each `{ tcp }` route's port for self-hosted hosts, plain HTTP for a Tunnel's connectors |
|  [07]   | Exposure        | Container or process routed only when a route or a `needs` key names it                         |
|  [08]   | Read timeout    | Its member's own, unless a route states `timeout`                                               |
|  [09]   | Proxy health    | Ping check                                                                                      |
|  [10]   | Visitor address | TCP peer under the self-hosted edge, the form's own header from its addresses alone             |

- Traefik's defaults drop requests when one of 2 replicas crashes or freezes, and these settings drop none sent on a fresh connection
- Request on a pooled connection to a machine lost in silence wrote its headers into the socket, and waits until its client gives up
- Retry resends a network error only before headers are written, and the member's own read timeout bounds no wait for response headers
- Bound on that wait makes each such request a 504 the retry resends, and cuts every answer slower than the bound
- Traefik 3.8.0 holds a `Failover` service with a health check of its own
- Checks read each process's own `ready` path, since a check on a path an app does not serve answers 503 to every request
- Releases add the new replica to every proxy serving its process, and wait for its check to pass on every proxy
- Replicas stating no `ready` wait for their container's start in place of a check
- Releases then remove the old replica from every proxy and drain it
- `plan` names each process a proxy serves that states no `ready`

### [15.5]-[ROUTES_AND_ZONES]

`zone` is a field of an environment, and every route of that environment answers under its zone:
- `route(target, { subdomain, path, timeout, zone, ca })` names a second zone by its own `zone`
- Routes are derived for each app with exactly one process holding a port, under its environment's own `zone`
- Zones of other environments change no derivation
- Every other route is declared: a second zone, a second process with a port, or a container
- Targets are a process, a container its environment declares, or `identity` passed uncalled, never a host name as text
- One visitor decodes a target: text as a container, a map as a process, `identity` as the directory, each field's path kept
- `subdomain` is labels under its zone by the domain label rule, the zone's apex when absent
- `path` starts at `/`, an omitted `path` is the address of `/`, and a path inside one port is app code
- Routes take no health path and no access policy, since a process's `ready` holds its health path once
- Stated routes at a derived route's zone and subdomain replace it, whatever their path
- `port` of a container means what a process's does: a route to it and a `ready` probe naming no port use it
- `plan` prints each route, stated or derived, by the host it answers at, as `route <host><path>: to <target>`, in JSON under `routes`

Hosts follow one rule for users and for vendors:
- Hosts users see are routes: `route(identity, { subdomain })` names an environment's directory, `auth` where it states none
- Passkeys bind to their directory's domain, so a directory's host is a fact of each person's account that a rename breaks
- Hosts only a vendor reads are derived: `hooks` for the relay, which Stripe alone reads
- `label` of an environment prefixes each of its names, so separate environments share one route list

| [INDEX] | [HOST]                   | [NO_LABEL]    | [UNDER_LABEL]         |
| :-----: | :----------------------- | :------------ | :-------------------- |
|  [01]   | Route at its apex        | Apex          | `<label>`             |
|  [02]   | Route with a `subdomain` | `<subdomain>` | `<label>-<subdomain>` |
|  [03]   | Directory, stated none   | `auth`        | `auth-<label>`        |
|  [04]   | Relay                    | `hooks`       | `hooks-<label>`       |

Check refuses each route and zone that a reader could read more than one way:

| [INDEX] | [REFUSED]                                                                  | [AS]                                                   |
| :-----: | :------------------------------------------------------------------------- | :----------------------------------------------------- |
|  [01]   | Route in an environment with no `zone`, naming no zone of its own          | Unhonored, naming `routes`                             |
|  [02]   | Route to a container its environment lacks, or to an undeclared process    | Unresolved                                             |
|  [03]   | Route to a process of an app its environment's `apps` leaves out           | Unresolved                                             |
|  [04]   | Route to a process or a container stating no `port`                        | Unhonored, by name                                     |
|  [05]   | Routes repeating one zone, subdomain, and path in one environment          | Duplicate of the address                               |
|  [06]   | One name of a zone, after `label`, routed from separate environments       | Duplicate, by its environments                         |
|  [07]   | Derived routes sharing one address, or at one another environment routes   | Duplicate, as stated ones                              |
|  [08]   | One name a zone holds twice: a route's, a directory's, or a relay's        | Duplicate, naming both                                 |
|  [09]   | One domain under separate zone values across environments, at any vendors  | Duplicate of the zone, once                            |
|  [10]   | Prefixed name past a label's 63 characters                                 | Refused by the domain rule                             |
|  [11]   | `path` or `timeout` on a route to a `{ tcp }` port                         | Unhonored, by name                                     |
|  [12]   | `ca` on a route to `identity`                                              | Unhonored, by name                                     |
|  [13]   | Host needing the self-hosted edge in an environment with no public machine | Unhonored, naming the host, its fact, and the machines |

- Routes stating `/` and stating no path, at one zone and subdomain, are routes of one path
- Environments routing one name are refused whatever their paths
- Duplicate zones are refused by the backend, at one vendor or across vendors
- Zones of one label pass check, and their vendor refuses each at planning, as Cloudflare refuses `zone:a.b`
- Cloudflare's grammar needs a dot and a last label of 2 to 20 characters
- Cloudflare zones belong to the one account their token reaches, and a token reaching more than one is refused with each listed

### [15.6]-[EDGE]

Edge takes its form from the environment's `forms`, else the backend's, else its self-hosted form, and route rows read the same under every form.

Every edge form gives each host it serves a certificate, a removal of a dead machine from new requests, and nearest-region routing or its stated absence:

| [INDEX] | [FORM]                | [CERTIFICATE]           | [DEAD_MACHINE]                      | [NEAREST] | [REACHES]                |
| :-----: | :-------------------- | :---------------------- | :---------------------------------- | :-------- | :----------------------- |
|  [01]   | Self-hosted           | Engine's, by DNS-01     | Edge check withdraws or moves an IP | None      | Machines' public address |
|  [02]   | `cloudflare.tunnel()` | Cloudflare's, one level | Connector gone                      | Closest   | Outbound connectors      |

- Hosts a form cannot serve take the self-hosted form, which `plan` prints with the fact that sent each
- Host needing the self-hosted form in an environment with no machine holding a public address is refused by name
- Change of form, of a whole environment or of one host, is a move the plan derives and shows

Under the self-hosted form:
- Each host is an A and AAAA record per machine with a public address, DNS-only, at a 60 s TTL, Cloudflare's floor outside Enterprise
- Firewall opens 443 and each `{ tcp }` route's port on those machines
- Every machine with a public address runs an edge check every 10 s, a step of `tend` on its own timer, pinging each peer's public address
- 3 failures in a row take the environment's edge lock in the store
- Where the vendor holds a free movable address, as DigitalOcean's reserved IPs within a datacenter, records name it and a peer takes it over
- Elsewhere the dead machine's records leave every host in one batch call, and 3 passes in a row return them
- Host's last record never leaves, so a partitioned checker lowers capacity and serves no error
- Machine leaving by plan has its records withdrawn and its connections drained first
- Clients move to another address only after a failed connect or from IPv6 to IPv4, so a dead machine stalls new connections until it leaves
- That window is 30 s of detection and the record TTL, or the reassignment under a reserved IP, which `plan` states, with no nearest region
- Host stating `ca` binds TLS options of `RequireAndVerifyClientCert` with that CA to itself alone, and `passTLSClientCert` hands an HTTP app the certificate
- `{ tcp }` route is a TCP router by `HostSNI`, passing TLS through to its process where it states `ca`, else ending TLS at the proxy
- Process behind a passed-through route receives its host's certificate, key, and CA as files its app record names
- Under `'cluster'` these are Gateway listeners with frontend validation by `caCertificateRefs`, and `TLSRoute` in `Passthrough` or `Terminate`

Under `cloudflare.tunnel()`:
- Its zone is Cloudflare's, and another zone vendor's is refused at check
- Each host it serves is a proxied CNAME to `<tunnel>.cfargotunnel.com`, of one remotely managed tunnel per environment, its token in the secret store
- Under `'machine'` a `cloudflared` container runs beside the proxy on up to 25 machines, chosen in the replica spread order and recorded
- Under `'cluster'` `cloudflared` is a Deployment of up to 25 replicas spread over the location label and hostname
- Cloudflare holds 25 active replicas per tunnel and 1,000 tunnels per account
- Each connector's one ingress rule is a catch-all to its proxy's plain HTTP entrypoint, the Gateway's Service under `'cluster'`
- Cloudflare forwards each request to the geographically closest connector and retries another when that connection fails
- Connectors dial out on port 7844, so a machine with no public address carries one as any other
- Each host takes one Cache Rule, edge TTL `bypass_by_default` and browser TTL from the origin
- Every such host shares Cloudflare's proxy and its failures, which `plan` states once per zone
- Cloudflare ends WebSockets when it restarts its servers
- Self-hosted form takes a route stating `ca`, since Cloudflare verifies a customer's own CA on Enterprise alone, five per account
- Self-hosted form takes a `{ tcp }` route, since Spectrum TCP is an Enterprise add-on and a Tunnel carries TCP only to a client running `cloudflared`
- Self-hosted form takes a name of more than one label, since Universal SSL covers apex and first-level names alone
- Self-hosted form takes a `timeout` past 125 s, since Cloudflare answers 524 there
- Self-hosted form takes a host of a self-hosted bucket's objects, since bodies stop at 100 MB and the terms reserve large files to paid products

Moving between the forms:
- To the Tunnel, connectors register first, a probe host passes, then each host's records become its CNAME in one batch call
- Leaving the Tunnel, certificates are ordered and 443 opens first, then each CNAME becomes records in one batch call
- Leaving path keeps serving one hour, past twice either TTL, so no request fails and only connections open on it end

Certificates of self-hosted hosts are the engine's, never a proxy's:
- Engine orders one certificate per name by ACME DNS-01 once, through `instant-acme`, holds it in the store, and writes it to every proxy
- Proxies ordering their own fail: 2 Traefik instances under HTTP-01 got one certificate and one 403
- Let's Encrypt allows 5 certificates per exact name set a week from any account, and exempts renewals ACME Renewal Information names
- Renewal is a step of `tend`'s system timer on an environment's machines, inside the window ACME Renewal Information gives
- Renewals take their environment unit's lock in the store, so one machine renews, and write the certificate to every proxy
- Certificates are files under `'machine'` and Secrets under `'cluster'`

## [16]-[MACHINES_AND_CLUSTER]

Every machine is a Linux computer an environment places things on, rented from a vendor or owned, and a cluster is K3s over the machines of one environment.

### [16.1]-[MACHINES]

`machine(name, capacity)` holds `id` and `capacity`, the vendor value or `ssh` value its builder takes second:
- Rented machines are created and destroyed through their vendor's provider, and an owned one is reached by `ssh({ host, user })`
- Machines hold capacity alone and name no service, and everything on one beyond its baseline is a container or a declared daemon
- Machine sits in one environment, so one reverse proxy instance holds its published ports, and a daemon's name holds one environment
- Check refuses a machine in more than one environment as `Duplicate` of `machine:<name>` by the backend alone
- Ten machines of unrelated purposes are ten machine values and an environment per purpose, since an environment groups machines with choices of form
- Swapping a machine edits one value, and each language's compiler checks that a machine named by `on` exists

Location of a machine is its vendor value's region, and its jurisdiction is the mapping of that region its vendor's file in `providers` holds:
- Environments whose machines share one jurisdiction hold every store, backup bucket, hosted form, mail region, and tried restore in it
- R2 buckets of such an environment take that jurisdiction, and a vendor with no guarantee there is refused by name
- Environments spanning jurisdictions derive none, which their plan states
- Tried restores run on an expiring machine of the environment's machine vendor in its location, sized from the backup
- With owned machines alone, a tried restore runs on the one with most room, listed as shared
- Residency for a tenant is a second environment

### [16.2]-[ACCESS]

Rented machine runs Debian 13 and is reached as `root`, or as a named user on Azure and Google Cloud:
- Its firewall is a resource of its vendor's provider opening port 22, and 443 and each `{ tcp }` route's port where the machine serves a self-hosted host
- Cloud-init installs the access key, a host key the engine generated, and `sudo`, at its first boot alone
- Azure's Debian 13 image runs cloud-init beside `waagent`, takes the cloud-config as `custom_data` of at most 64 KB, and refuses `root` as its admin
- Google Cloud's Debian 13 image runs Google's guest agent and no cloud-init, and takes the access key as `ssh-keys` metadata for a named user
- Every vendor machine resource holds its first-boot fields (`user_data`, `ssh_keys`) under `ignore_changes`
- Keys changed later are a marked file of the baseline
- DigitalOcean's provider sets `ForceNew` on `user_data` and `ssh_keys` of `digitalocean_droplet`, so a change replaces a Droplet with its volume
- AWS restarts an instance on such a change, OVHcloud wipes its disk, and Vultr ignores it

Owned machines are reached as their stated `user`, `root` where absent:
- That user holds passwordless sudo, since the baseline writes system units
- Every root step and every system file runs on an exec channel under `sh -c 'test "$(id -u)" -eq 0 && exec "$@"; exec sudo -n "$@"'`
- That wrapper runs the step directly for `root` and through `sudo -n` for a sudo user, so a root machine with no `sudo` takes system files
- Its SSH key sits in the secret store by machine name

Host keys are kept in the store's record of each machine:
- Host key of a rented machine is an Ed25519 key the engine generates and cloud-init writes, its public half kept in that record
- Google's guest agent writes its own host keys at first boot and publishes each public half as guest attribute `hostkeys/<type>`
- On Google Cloud the engine reads `hostkeys/ssh-ed25519` by API, or a `startup-script`, which runs at every boot, writes the engine's key
- Host key of an owned machine is learned at its first `apply` and kept there, and a changed key is refused by name
- Each is compared by key data, never by `PublicKey` equality, which takes a `.pub` file's comment so a key from a file never equals the wire's

One SSH connection per machine holds everything the engine does there:
- It holds the baseline, supervisor files, the registry tunnel, the Git endpoint, and each build
- Docker's API runs through `docker system dial-stdio` on an exec channel per request
- Each file reaches a machine on an exec channel's standard input, staged under a `mktemp` name beside its path, with `Channel::eof` after its bytes
- Staged file whose byte count differs from the count sent, or whose write fails, is removed, and a whole one takes its mode and then its name by `mv -f`
- Mode sent is the permission bits alone, so a mode read from a local file's metadata holds no file type
- `russh-sftp` does not enter

### [16.3]-[BASELINE]

Every machine holds a fixed baseline, and nothing else is managed on its host:
- Under `'machine'`: Docker Engine, Git, the store filesystem, the join to the backend's tailnet, the `tend` system timer, and the daemon units the engine writes
- Under `'cluster'`: K3s and its cluster baseline in place of Docker Engine, with the same store filesystem, tailnet join, `tend` timer, and daemon units
- One converge path over SSH brings a rented and an owned machine to that baseline, so it rises with each release of this product
- No configuration tool is written anew, and no general package or file management exists

Each step of the baseline:
- Docker Engine is installed by Docker's own convenience script, fetched at a pinned commit with its hash checked, run at the pinned Engine release
- Deploying computer fetches that script and the machine runs it from standard input, as `sh -s -- --version <release>`, keeping no file of it
- Kamal, Coolify, Dokploy, and Uncloud install Docker by the same script
- Docker step runs only where Docker is absent, its release unread, or older than the pin, so a newer Docker stays
- Docker at or past the pin with neither `docker.service` nor `docker.socket` active is started by `systemctl enable --now docker.service`
- Users other than `root` join group `docker`, and the engine opens a new SSH connection after it, since a session keeps the groups it began with
- Git comes from the machine's own `apt-get` or `dnf`, which Docker's script serves, since Docker's builder fetches a build's input with Git
- Store filesystem's unit attaches its file to a loop device and mounts it before Docker or K3s starts
- `xfsprogs` comes from the machine's own `apt-get` or `dnf`
- Tailnet join is `tailscaled` in kernel TUN mode, since a machine advertises its container ranges, which userspace mode cannot route
- `tend` timer runs the engine's own Linux binary, which the deploying computer copies to the machine over SSH

### [16.4]-[CLUSTER]

Every cluster is K3s that this product installs on an environment's declared machines:
- Environments never share a cluster, since a machine sits in one environment
- `'cluster'` over one machine is valid, since K3s runs every control plane component in one process
- K3s servers need 2 cores and 2 GB of memory, and an agent 512 MB
- Nodes run the containerd K3s packages, and no Docker setting applies to them

Every cluster starts on embedded etcd with `--cluster-init`:
- Its servers are the machines of the location holding most of its machines, 3 where that location holds 3 or more, else one
- Every other machine joins as an agent
- Servers are kept by name and changed one member at a time while quorum holds
- K3s snapshots etcd to the environment's backup bucket by `--etcd-s3`, and the server token sits in the secret store
- Lost quorums restore by `--cluster-reset --cluster-reset-restore-path`
- K3s states that embedded etcd servers belong in one location, and a snapshot restores only with its original token

Parts a cluster holds beside K3s, each in the cluster baseline:
- No storage class: each stateful instance's claim binds the `local` PersistentVolume of its project on its recorded node
- One Gateway API implementation per environment, in place of K3s's bundled Traefik, whose Gateway provider is off
- Each self-hosted host's certificate is the one the engine orders by DNS-01, written as a Secret, so no certificate controller runs in a cluster
- K3s's `--embedded-registry`, with a mirror of a name no registry holds, since a node has no Docker daemon to build on or load into

Images reach nodes with no registry stated:
- Engine writes each image as an archive into `agent/images/` of up to 2 nodes, and the embedded registry serves it to every other node
- Every image a kept release names is kept as an archive by digest in the environment's backup bucket
- Engine writes an image from that archive to a node whenever no node holds it
- Signed pull of a row's image is a Secret of type `kubernetes.io/dockerconfigjson` holding its host's entry, named by that workload's `imagePullSecrets`
- Catalog workloads name no pull Secret, and K3s's embedded registry serves a signed image to other nodes with no credential

### [16.5]-[WORKLOADS]

What each thing becomes under `'cluster'`:

| [INDEX] | [THING]                                                        | [BECOMES]                                                       |
| :-----: | :------------------------------------------------------------- | :-------------------------------------------------------------- |
|  [01]   | Process, or container restarting always with a stable lifetime | Deployment, or StatefulSet with a volume                        |
|  [02]   | Row of neither `on` nor `replicas`                             | DaemonSet, one copy per node                                    |
|  [03]   | Any other container                                            | Pod with no controller, `restartPolicy` from its `keep.restart` |
|  [04]   | Part instance                                                  | Its member's `cluster` form                                     |
|  [05]   | `once` task                                                    | One Job with no retry of its own                                |
|  [06]   | Daemon                                                         | Node's systemd unit, written over SSH, every field honored      |

- Pods with no controller keep their identity, start, attempts, deadline, and last state in the engine's record
- `tend` runs on every node and deletes a Pod past its deadline or whose `restartCount` reached `attempts`
- `tend` removes an ephemeral Pod at its session's end
- Renewal of an expiring Pod counts bytes it received from any address but its node's, read from conntrack accounting
- `stop.signal` sets `lifecycle.stopSignal` with `os.name: linux` on every Pod, with `ContainerStopSignals` on at the API server and every node
- Daemons stay a systemd unit, since each has a command and no image and a K3s node runs systemd
- Daemons a `place` row places run on each node that row names, and one no row places runs on every node, nodes joining later included
- Cluster objects are the cluster driver's record, written by server-side apply under one field manager, with labels
- No consumer meets the cluster's container runtime, and app rows never name the cluster

## [17]-[DOCKER]

Docker is the one container engine on a developer computer and on a machine, and the Mac's Linux guest is this product's own work.

### [17.1]-[ENDPOINTS]

Engine's Docker is derived from the computer alone, and no consumer names a socket:

| [INDEX] | [COMPUTER] | [DAEMON]                             | [ENDPOINT]                                                                  |
| :-----: | :--------- | :----------------------------------- | :-------------------------------------------------------------------------- |
|  [01]   | Linux      | System's rootful daemon              | `/var/run/docker.sock`                                                      |
|  [02]   | Mac        | Rootful daemon in the engine's guest | `lima/zirbana/sock/docker.sock` of the engine's folder, which Lima forwards |
|  [03]   | Machine    | Rootful daemon on that machine       | `docker system dial-stdio` on an exec channel of its SSH connection         |

- No `DOCKER_HOST` and no Docker context is read, so a daemon never moves between commands and no container is made twice
- Docker Desktop, a rootless daemon, another guest, and a user's own Lima, Colima, and contexts stay as they are and are never used
- Docker is rootful everywhere: rootless Docker refuses ports under 1024, drops limits, hides client addresses, and no deploy peer supports it
- Developer computers are Macs and Linux computers and every machine is Linux, so no endpoint is a setting of a backend
- Each machine row yields one endpoint, and this computer is the one implied machine of `local`

Differences between endpoints divide by owner, and no Docker profile exists for a consumer to select:

| [INDEX] | [DIFFERENCE]                                    | [OWNER]                                                    |
| :-----: | :---------------------------------------------- | :--------------------------------------------------------- |
|  [01]   | Endpoint of a daemon                            | Derived from this computer or a machine row                |
|  [02]   | Size of the Mac's guest, and when Docker starts | `docker` of `local`, with defaults                         |
|  [03]   | Daemon settings                                 | Daemon's owner, since the engine writes no `daemon.json`   |
|  [04]   | Logging, restart, health, stop, and limits      | Container defaults of this product, changed through `keep` |
|  [05]   | Image, values, and departures from a default    | Consumer                                                   |

- Container defaults hold only features every endpoint supports, so one container declaration runs unchanged on Linux, in the guest, and on a machine
- Each default that a guest system or a Linux computer's rootful daemon lacks is refused at planning, naming that system

### [17.2]-[API]

Docker driver reaches every daemon through `bollard`'s custom transport. Its closure opens a Unix stream to the socket, or to a machine an exec channel running `docker system dial-stdio`, speaks HTTP/1 through `hyper`, writes each request's path as `/v1.53<path>` from `bollard::API_DEFAULT_VERSION`, and sets `Host: api.moby.localhost`. `bollard` 0.21.1 hands a custom transport `unix://<addr><path>` with no `Host`, which Docker refuses, and Moby's own client sends that `Host` to a local socket, so one modifier serves every transport until a `bollard` release sends the prefix itself.

- Each request opens its own connection and keeps none idle, as `bollard`'s own `connect_with_unix` sets `pool_max_idle_per_host(0)`
- Every request names Docker API 1.53, the newest version the `bollard-stubs` models hold, and the number rises as those models rise
- No older daemon is served: 1.53 refuses Docker 29.1 and older, and Docker's first release serving 1.53 also serves BuildKit's gRPC on its socket
- Later versions add nothing the engine sends but the per-device blkio update of 1.55
- Older daemon's refusal, status 400 with text calling the client version too new, is reported with the command that installs the pinned release
- No field is dropped in silence, and the engine writes no version check of its own
- On a Mac a guest at another Docker release is a planned restart that raises it to the pin, so that refusal never arises there

Each call waits for the head of its answer, and `bollard` bounds the transport's future, which ends at that head:

| [INDEX] | [CALL]                          | [WAITS]                                                 |
| :-----: | :------------------------------ | :------------------------------------------------------ |
|  [01]   | Any call                        | 120 seconds, `bollard`'s default                        |
|  [02]   | Wait on an exit or on `healthy` | Its `within` alone, since Docker sends the head at once |
|  [03]   | Stop                            | 120 seconds and the container's `StopTimeout`           |
|  [04]   | Image build                     | 30 minutes with no status of its solve                  |

- One limit serves every call until one needs its own, and a socket that never answers ends at it
- Docker answers a stop once the container stopped, its `StopTimeout` after the signal at most
- Builds from nothing outlast 120 seconds under emulation, and the head of a build's answer arrives when it ends
- BuildKit's `Control.Status` streams each step's progress beside the solve, so a build still working never meets that limit

### [17.3]-[LINUX]

On a Linux computer with no Docker the engine installs it, as Kamal, Coolify, Dokploy, and Uncloud install it:
- Docker's install script is fetched at commit `8ad27bd` of `docker/docker-install` with its SHA-256 checked
- It runs as `sudo sh install.sh --version 29.10.1`, the pinned Engine release, then `sudo usermod -aG docker <user>`, asking for sudo once
- Root logins run the script with no `sudo` and no `usermod`
- Pin of the script alone installs whatever release the script names, so the script runs with `--version`
- Docker's package repository stays, so a later system upgrade raises Docker, since a hold keeps an old release
- Login of id 0 joins no group
- With no terminal each step runs `sudo -n`, and its refusal names the command to run, since a CI run has no one to answer a prompt
- Distributions Docker's script does not support are refused with the command to run
- `plan` reads Docker only where its socket exists and installs nothing, and `apply` installs it where a container is wanted
- Docker's script runs only where no unit is installed
- `systemctl cat docker.socket` exiting 1, as it does for every unit it cannot read, or a computer with no `systemctl`, reads as no unit
- Socket present with its daemon stopped, absent where `systemctl cat docker.socket` finds the unit, or still absent after the script, is refused
- That refusal names `sudo systemctl enable --now docker.socket`, since that daemon belongs to the computer's owner
- On a Mac a guest's socket that answers no daemon is refused naming `zirbana up`, which starts the engine's guest
- Process whose user id names no user of `/etc/passwd`, or a name the user name rule refuses, is refused
- Machine's baseline takes the same install, and the engine opens that machine's SSH connection again after it

Socket refused with `EACCES` while `/etc/group` lists the user in `docker` makes the engine run itself again once, as `sg docker -c <line>`, `<line>` being `exec /bin/sh -c 'eval "$ZIRBANA_RERUN"'`. Processes keep the groups their login gave them, and `sg` serves the group until the next login. Shadow's `sg -c` hands one string to `/bin/sh -c`, and util-linux's to the login shell `/etc/passwd` names, whose startup files run first and can change `PATH`. That `<line>` is fixed and holds no backslash, so `/bin/sh`, bash, zsh, tcsh, and fish read it alike and no word of the engine's passes through the login shell. `ZIRBANA_RERUN`, in the environment `sg` keeps, holds `unset ZIRBANA_RERUN; PATH=<path> exec <engine> <arguments>`, which `/bin/sh` alone reads. `<path>` is the engine's own `PATH`, which the line sets back over the startup files' and unsets where the engine held none, and `HOME` reaches it unchanged. Each word is quoted for a POSIX shell by `shlex::bytes::try_join`, which passes hostile words through macOS `/bin/sh`, dash, and BusyBox ash byte for byte and refuses NUL.

- User `/etc/group` does not list in `docker` is refused, naming `sudo usermod -aG docker <user>`
- Process that already holds `docker` and is still refused fails, naming the socket

### [17.4]-[MAC_GUEST]

Lima alone runs the Mac's guest `zirbana`, with no `docker` client on the Mac and no Docker context written:
- `limactl` 2.3.0 is pinned by version and published SHA-256, one archive per Mac architecture, as `LIMA` of `crates/drivers/src/docker/guest.rs`
- Its archive is unpacked whole into the engine's folder beside `bin`, since `limactl` reads its sibling folders
- Docker's install script is fetched to `lib/install.sh` of the engine's folder at the commit and SHA-256 Linux uses
- Each fetch holds its bytes until their SHA-256 equals the pin, and follows at most 10 redirects
- Redirect whose `Location` is no text fails naming that header
- Fetch fails after 30 seconds with no answer or no body frame
- Fetched files are written by the store's atomic write, then `<program>.sha256` holding the pin's bytes, so a held receipt beside its program skips the fetch
- `limactl` runs with `LIMA_HOME` at `lima/` of the engine's folder, created before the first call, and with the engine's `bin/` first on `PATH`
- Each `limactl` step reads no terminal, takes an empty standard input but for a new guest's file, and writes to the engine's stderr
- Lima reads `LIMA_HOME` for every guest, so a user's own guests and `~/.docker` stay as they are
- Docker is reached at `lima/zirbana/sock/docker.sock` of the engine's folder

Engine's guest file states:

| [INDEX] | [FIELD]         | [VALUE]                                                                                         |
| :-----: | :-------------- | :---------------------------------------------------------------------------------------------- |
|  [01]   | `vmType`        | `vz`                                                                                            |
|  [02]   | `base`          | Lima's own `template:_images/debian-13`                                                         |
|  [03]   | `cpus`          | `cpus` of `docker`, else every processor of the Mac                                             |
|  [04]   | `memory`        | `memory` of `docker`, else half the Mac's, in bytes rounded down to a whole MiB, 1 MiB at least |
|  [05]   | Disk            | Lima's 100 GiB                                                                                  |
|  [06]   | Mounts          | None                                                                                            |
|  [07]   | `containerd`    | Off for system and user                                                                         |
|  [08]   | `param.release` | `29.10.1`, the pinned Docker Engine release                                                     |
|  [09]   | `provision`     | Install script as `data` at `/usr/local/lib/zirbana/install.sh`, and a `system` script          |
|  [10]   | `docker.socket` | `SocketUser` of the guest's user, by a `yq` provision                                           |
|  [11]   | `portForwards`  | `/var/run/docker.sock` to `{{.Dir}}/sock/docker.sock` of the guest's folder                     |
|  [12]   | `hostResolver`  | `host.docker.internal` as `host.lima.internal`                                                  |
|  [13]   | Rosetta         | Off, with no handler for an amd64 program                                                       |

- Lima's `template:_images/debian-13` is Debian 13 `genericcloud` for both architectures at its digests, and its SSH-delay provision
- `system` script runs on each boot, exits where `dpkg-query` reports `docker-ce` at `5:<release>-*`, and else runs the install script
- That install raises Docker in place with its volumes and images, and every release Docker's repository holds for Debian 13 serves the engine's API
- Apple's Virtualization framework refuses memory not divisible by 1 MiB, and Lima passes the file's bytes as stated
- Stated `cpus` or `memory` reaches the file as stated whatever the Mac holds, since neither Lima nor the planner knows Apple's limits
- Each guest Apple refuses fails its command with Lima's error and stays stopped
- Guest of 2 CPUs and 2 GiB links no Rust or .NET build, and no row of the model mounts a host folder
- Debian 13's image is the smallest that ran the pinned release under `vz` with ports on loopback alone
- Lima registers Rosetta's handler only where `vmOpts.vz.rosetta` enables it, and the file installs no emulator
- Each amd64 program in the guest so exits 255 with `exec format error`

With no `start` in `docker` of `local`, the first command of each boot that needs Docker starts the guest: `limactl start --name zirbana --tty=false -` with the engine's file on standard input where no guest was made, and `limactl start --tty=false zirbana` where it is stopped or Lima lists it `Broken`. `limactl start` returns once the guest is ready, leaves its host agent running, and first recovers from the stale host agent and orphaned driver an unclean end leaves. Lima lists a guest `Broken` whenever `ha.pid` names a live process other than its host agent, and `limactl start` recovers it only where `ha.sock` refuses a connection: with no `ha.sock` beside a reused PID it exits 1, and the command fails with Lima's error. Command that needs no Docker leaves a guest that does not run as it finds it, an edit of its file included. Nothing stops the guest but a restart of the Mac or a stated act, since a guest stopped after each command stops every stable container with it.

- Command that acts on the guest holds an exclusive lock on `lima/start.lock` of the engine's folder through `File::lock` on a blocking task
- Second command waits on that lock and wakes at its release, since `limactl start` run twice at once on one guest fails one start and stalls the other

`start: 'login'` writes the launchd agent `zirbana.lima` in `gui/<uid>`:
- It runs `/usr/bin/lockf -k <folder>/lima/start.lock <folder>/bin/limactl start --tty=false zirbana` with no `--foreground`, and a run that finds the guest running exits 0
- `lockf` takes the BSD `flock` that `File::lock` takes, so the agent and a command wait on each other's start
- `-k` keeps the file, whose removal would let a later holder lock a new file beside one still held
- Lima's host agent holds the guest in a process group of its own, so a kill of the job or a `bootout` leaves the guest running
- It sets `RunAtLoad`, `KeepAlive` true, `LIMA_HOME`, and `PATH` of `<folder>/bin:/usr/bin:/bin:/usr/sbin:/sbin`
- It writes no `ProcessType`, since `Background` throttles a guest that builds
- Its output goes to `logs/zirbana.lima.log`, a job log `tend` rotates and keeps
- With no `start`, `plan` removes a held agent

Planned restart of the guest:
- Stated `cpus` or `memory` of `docker`, or the pinned release, that differs from `limactl list --json zirbana`'s listing is a planned restart
- Lima lists a stopped guest's sizes and file as it lists a running one's, and memory compares in bytes
- `plan` names the restart, then each running container of every project this computer's Docker holds, before the engine's own rows
- `apply` runs `limactl stop zirbana`, which waits for the guest's own shutdown, where the guest runs
- It then runs `limactl edit --tty=false` with a `--set` of each changed `.cpus`, `.memory`, or `.param.release`
- Last it runs `limactl start --tty=false zirbana`
- `limactl edit` refuses a running guest, and `limactl start` ignores a running guest's file
- Under `start: 'login'` the agent is booted out before any step of the guest, and the daemons' plan loads it again
- `bootout` of an agent of plain starts stops nothing, so that order leaves no agent restarting the guest midway

### [17.5]-[MACHINES]

Docker on a machine is reached through `docker system dial-stdio` on an exec channel of the machine's one `russh` connection, one channel per request, the one stream form to a machine's Docker. Tailscale SSH refuses a forwarded stream to `/var/run/docker.sock` as `AdministrativelyProhibited`, forwarding sockets under the user's home, `/tmp`, or `/run/user/<uid>` alone by a fixed path check no setting changes. `dial-stdio` is how Docker's CLI reaches a daemon over SSH, and it holds under OpenSSH's `AllowStreamLocalForwarding no`.

- Connection reaches `(host, 22)` and authenticates within 30 seconds with `TCP_NODELAY`, offering the kept key's algorithm alone
- Keepalive every 15 seconds ends it after 3 are missed
- It logs in as `root` where `ssh` states no `user`, and authenticates by the store's key
- It compares the presented host key's key data with the store's, refusing another by both SHA-256 fingerprints, since Tailscale SSH accepts any key
- Remote forward binds port 0 on the machine's `127.0.0.1`, the one bind Tailscale SSH allows
- `git daemon`'s forward alone keeps its repository's port
- Stated forward port is the port bound, and one another connection holds is refused at once, naming the port
- Connection's forwards end once its last handle drops, an open forwarded connection included, so a later connection binds the port at once
- Forward's refusal is named when it is attempted, never at planning, since no setting can be named there
- Failed `dial-stdio` ends its stream, naming its stderr, and the request reading it fails with that failure

### [17.6]-[OBJECTS]

Docker objects are their own record, by the model Docker Compose proves, and no state file holds one. Labels sit under `zirbana.`, the identity prefix:

| [INDEX] | [LABEL]               | [ON]                       | [VALUE]                                                                 |
| :-----: | :-------------------- | :------------------------- | :---------------------------------------------------------------------- |
|  [01]   | `zirbana.project`     | Container, volume, network | `<backend>.<environment>`, `fixture.<label>`, or a word of the engine's |
|  [02]   | `zirbana.name`        | Container, volume          | Identity, `<kind>:<name>`                                               |
|  [03]   | `zirbana.config-hash` | Container                  | Config hash                                                             |
|  [04]   | `zirbana.image`       | Container                  | Image digest as pulled                                                  |
|  [05]   | `zirbana.lifetime`    | Container                  | `ephemeral`, `expiring`, or `stable`                                    |
|  [06]   | `zirbana.renew`       | Expiring, renewed          | `activity`                                                              |
|  [07]   | `zirbana.time`        | Expiring, renewed, helper  | Its time in jiff's friendly form                                        |
|  [08]   | `zirbana.deadline`    | Expiring                   | First deadline, an RFC 3339 instant in UTC                              |
|  [09]   | `zirbana.session`     | Session-held               | Session label                                                           |
|  [10]   | `zirbana.engine`      | Session-held               | Engine version                                                          |
|  [11]   | `zirbana.uploads`     | Part taking files          | SHA-256 in lowercase hex of its uploads                                 |

- `zirbana.renew` and `zirbana.time` mark an expiring container that states `renew`, and session-held ones a development part's
- Words of the engine are `sandbox`, `session`, `helper`, and `registry`, which hold no dot, so none equals a backend's project
- `tend` reads no definition, so a renewal takes its time from `zirbana.time`
- `zirbana.lifetime` marks every container, a stable one among them, so a stable container differs from one an older engine made by one value
- `zirbana.uploads` hashes the RFC 8785 array of each uploaded file's path, uid, gid, and bytes in hex
- Volume holds `zirbana.project` and `zirbana.name`, a network `zirbana.project`, and neither holds a config hash
- Fixture's network also holds `zirbana.session` and `zirbana.engine`, since every container joining it is its session's, and ends with that session
- Backend's network holds neither, since Docker fixes a network's labels and a declared container may join it after an `up`
- Backend's network that no container joins once its session ends is removed by the next `plan` and `apply` of its backend
- Absent labels differ from every wanted value

Names:
- Row's container is `zirbana.<backend>.<environment>.<name>`, since one daemon holds one container per name
- Separate backends can each declare one name
- It joins the bridge network `zirbana.<backend>.<environment>` under its row name as alias, both in its body as `NetworkMode` and `EndpointsConfig`
- Project holds one network, wanted while one wanted container joins it, so an empty backend leaves nothing in Docker
- Telemetry's instance holds a network of its own beside its project's
- Object storage's instance holds a network of its own, `zirbana.<backend>.<environment>.<instance>`, and publishes no port
- Reverse proxy joins its project's network and each such network, under its row name as alias on each
- Network of an instance takes the session and engine labels every container joining it holds, so it ends with its session
- Part's volume takes its container's name
- Derived instance whose container name equals a declared container's, its PgBouncer's `<instance>-pgbouncer` among them, is refused at planning
- That refusal is `Duplicate` of that name, naming the container and the instance, as a declared `main` or `cache` takes a derived name
- Part's volume is a `local` volume binding its project's folder, so its data outlives the volume and leaves with the folder at `zirbana delete`
- Engine never recreates a volume, and a network's configuration is its name and driver, which the engine fixes

Development part's volume is a change of its own in the plan, made before its container, labelled `zirbana.project` and `zirbana.name` and never `zirbana.session`. Volume Docker makes for a mount holds no label, and the session's removal deletes every volume holding `zirbana.session`, where a development part's volume outlives its session.

Container's create body:
- `command` is Docker's `Cmd`, and its image's `Entrypoint` stays, as Compose and Testcontainers pass a command
- Official image's entrypoint steps down from root before it runs that command
- `StopSignal` is `SIG<name>` only where `keep` states a signal, and a container that states none keeps its image's signal
- `postgres:19` states `SIGINT`, which a written `SIGTERM` turns into a shutdown that waits on every client, and Docker stores a signal as sent
- `StopTimeout` is `keep.stop.within` in whole seconds rounded up
- Restart policy `no`, `on-failure` with `MaximumRetryCount` of `attempts`, or `unless-stopped` follows `restart`, its count 0 outside `on-failure`
- Ephemeral container takes `AutoRemove`
- Body that states `Memory` states `MemorySwap` equal to it
- Docker sets a swap limit of twice the memory where none is stated, and refuses a memory update past it unless swap rises with it
- Docker reports a stated swap as sent
- Field no writer states and no default of this product fills is absent, an empty variable map among them
- Docker reads an absent `Env` and `"Env":[]` alike, and a bare container's hash then holds no key its body does not send
- On Linux `ExtraHosts` holds `host.docker.internal` at the default bridge's IPv4 gateway, one address family
- Create's warnings go to the engine's stderr and fail nothing

Each container sets its own log driver, `json-file` with `max-size` and `max-file` from its log limits, `tag` `{{.Name}}`, and `labels` `zirbana.project,zirbana.name`, alike in the guest, on a Linux computer's daemon, and on a machine. Engine writes nothing into a daemon's `daemon.json`, since a Linux computer's daemon settings belong to its owner and one setting per container reads alike on every endpoint.

File a part reads at its first start, as Valkey's ACL file and PgBouncer's `pgbouncer.ini` and auth file, is uploaded into its created, unstarted container by `upload_to_container` at `/`. One tar holds an entry per file at its path, each at mode 0600 and owned by the image's user, between the create and the start, and a recreate's new container takes them before the old one stops. Created container's `/data` is its volume, an upload needs no helper container, and `pgbouncer` as root exits with an error. `zirbana.uploads` makes a file a newer catalog writes recreate its container, which a hash of the create body alone misses.

### [17.7]-[CONFIG_HASH]

Config hash is SHA-256 over the RFC 8785 bytes, written by `serde_jcs`, of the `ContainerCreateBody` the driver sends, and `hex::encode` writes it as 64 lowercase hex digits. It covers exactly what Docker receives, in Docker's own field names, which Docker's API freezes. Its byte form is frozen and tested, since any change to it recreates every container of every consumer.

Fields cleared before hashing, the ones Docker changes in place:
- `Labels` and `HostConfig.RestartPolicy`
- Each resource Moby's update applies at API 1.53: `CpuShares`, `Memory`, `BlkioWeight`, `CpuPeriod`, `CpuQuota`, `CpuRealtimePeriod`
- And `CpuRealtimeRuntime`, `CpusetCpus`, `CpusetMems`, `MemoryReservation`, `MemorySwap`, `NanoCpus`, and `PidsLimit`

Fields Docker fixes at create stay in the hash:
- Five per-device blkio lists, until the engine names 1.55, since below it Moby's update sets them to nothing
- `CgroupParent`, `Devices`, `DeviceCgroupRules`, `DeviceRequests`, `MemorySwappiness`, `OomKillDisable`, `Init`, and `Ulimits`
- `CpuCount`, `CpuPercent`, `IOMaximumIOps`, and `IOMaximumBandwidth`

Images in the hash:
- Row's image is hashed as its normalized reference, `busybox:1.37.0` as `docker.io/library/busybox:1.37.0`
- Member image is hashed as the `sha256:<digest>` text it is created from, naming no repository
- App image is hashed as the `sha256:<digest>` its store names it by, naming no registry or port
- One image pulled from either repository or built here so hashes alike, where a repository in the text gives it a separate hash per repository

### [17.8]-[PLAN]

`plan`, `tend`, and the session process read Docker by listing and watch no event stream, since the engine is no resident watcher and each reader runs at a moment of its own:
- `plan` lists and inspects every container labelled with its project's `zirbana.project`
- It lists every container named under `zirbana.<backend>.<environment>.` with no label filter, the volumes under that prefix, and every network
- Docker reads a `name` filter as a regular expression, so that prefix reaches it anchored and escaped
- Container's `image` and an app's `image(reference)` decode through `oci-spec`'s `Reference`, so each reader takes its registry, repository, tag, and digest
- Reference with neither tag nor digest takes tag `latest` at decode, and each image's text is its normalized reference
- Wanted digest is a reference's own digest, or for a reference by tag the `Docker-Content-Digest` its registry read answers at `plan`
- Catalog pin needs no registry call, and a tag moves with its name unchanged
- Each container's reference takes one registry read at `plan`, on the engine's own `hyper` client
- Plan of a named environment reads each placed container's reference and each placed app's `image(reference)` the same way
- Read opens with an anonymous `HEAD /v2/<name>/manifests/<reference>`, accepting the OCI and Docker index and manifest types
- Planner judges each answer of a read, the token request's included, and names the next request or the pull, and the driver sends what it names
- Each request of a read fails after 30 seconds with no answer or no body frame
- Answer 200 ends it, as Quay and MCR answer a public image
- Answer 401 under a `Bearer` challenge sends a `GET` of its `realm` with its own `service` and `scope`
- That token request answers a `token` or `access_token`, and the `HEAD` is sent again with it
- Token answer holding neither fails `plan` as JSON the engine cannot read, naming the reference
- Docker Hub, GHCR, and ECR Public so answer a public image in 3 requests, and Docker Hub counts no `HEAD`
- Answer 401 or 403 to that token request or to the `HEAD`, or 401 under a `Basic` challenge, makes the read signed by its host
- Signed read follows a refused anonymous one alone, so a public image of a held host reads anonymously
- Signed read finds its credential by the reference's registry, Docker Hub's as `docker.io`
- Signed read sends the host's credential as Basic to the token request, or to the `HEAD` itself under a `Basic` challenge
- Its 200 plans the pull signed by that host, and the plan line names the host
- Signed pull with no credential of its host held is `Unresolved`, naming the reference, the host, and `DOCKER_AUTH_CONFIG`
- Every such pull of one plan is refused together, in the order of its reference's text
- Held `DOCKER_AUTH_CONFIG` that does not decode reads every image anonymously
- Signed read still refused, or an answer no credential changes, fails `plan` with the registry's status and body, naming the reference
- Answer 200 to a reference by tag with no `Docker-Content-Digest` text fails `plan` naming that header
- Answer 401 with no challenge the read can parse fails `plan` naming `WWW-Authenticate`, and logs each challenge that failed to parse
- `http-auth` parses each challenge, and the read keeps no token past the plan
- Tag whose registry `plan` cannot reach fails `plan` with the driver's error naming the reference, and with no `Refusal`
- `Refusal` belongs to a relation a document breaks, and an unreachable registry breaks none

Container holding the engine's labels is planned as its labels state, reading from `inspect_container` only its restart policy and resources:
- `config-hash`, `image`, `lifetime`, `renew`, `time`, `session`, `engine`, or `uploads` label that differs from the wanted one is a recreate
- Resource Docker holds that its row leaves unset is a recreate, since no update clears one
- Differing restart policy, or a resource its row states that Docker holds otherwise, is an update in place
- Unset wanted resource or retry count reads as Docker's reported zero, empty text, or `false`
- Update holds the wanted restart policy and each differing resource, with `MemorySwap` beside any `Memory`
- Container recreated by hand under copied labels is planned as unchanged
- Compose compares its hash label and never an inspect, since a hash recomputed from an inspect differs on every run by image and host defaults

Wanted container name, the project's network name where a wanted container joins it, or a part's volume name, held by an object without its project's `zirbana.project`, fails `plan` with no `Refusal`. Each such failure names the holder's kind, a container's or network's id in 12 characters where Docker gives one, and that a container or network must be removed or renamed, and a volume removed, for the engine to take its name. Engine removes and renames nothing it did not label. Docker refuses a create of a held name with status 409, and from API 1.44 a second network of one name; a listing by label never sees an object made by hand, so `apply` would fail after its other changes, where a plan that fails whole fails before any. Docker renames no volume.

Changes `plan` names beside each container's:
- Removal of each container of its project that no row wants, except one holding `zirbana.session`
- Each development part an `up` holds is so no orphan
- Merge that deletes a row is the stated act that ends a stable container, and delivery is one merge
- Creation of each network a wanted container joins, and the removal of a network of its project that no wanted or session-held container joins
- One `Pull` per image a create or a recreate needs, the probe helper's at its pin's digest for each container `apply` creates and starts
- Pull of a reference by tag names its tag, `latest` where its text named none, since Docker pulls every tag of a repository whose reference names neither

### [17.9]-[APPLY]

One `apply` carries the plan out in stages, each running its changes at once up to its parallel bound, the computer's processor count unless stated:
1. Pulls, the project's network, part volumes, and removals of containers no row wants
2. Creates, recreates, and updates of declared containers and each part's first unit
3. Same for each part's next unit, one stage per unit, each once the units before it are ready
4. Removals of networks no container joins

Removed container frees its name before a create takes it, and a volume exists before its container.

- Pull is skipped where the local image's id or `RepoDigests` holds the wanted digest
- Id or `RepoDigests` entry that reads as no digest fails the pull, naming the image and that text
- Else each route is tried in order, each registry of the image, then for a member image a local build
- Signed route sends its host's credential as `X-Registry-Auth` in base64url with padding, since Docker reads unpadded text as no credential
- Docker's API takes registry authentication from its client on each call, so no credential is written on a machine
- Catalog pulls and the base pulls before a solve send no credential, so a revoked credential fails no catalog pull
- Anonymous pulls count against each daemon's own address, so a machine added shares no account's limit
- Image a route brings without the wanted digest fails as moved, since a create from a tag runs whatever image that tag names
- That check finds a tag moved between `plan` and `apply`, and a member build reaching another digest than its pin fails as unreproduced
- Create sends the wanted body under its name and uploads its files, then starts it where `start` is `'boot'` and holds it to its start gate
- Recreate follows Compose's order: create as `<id12>_<name>` with its uploads, stop the old, remove it, rename the new, then start and gate
- Stop sends no `t`, so Docker waits the container's own `StopTimeout`, which Moby's stop reads where a request sends none
- Removal stops a container within its own `StopTimeout`, then removes it by force with its anonymous volumes
- Every forced removal Docker answers 409, a removal another holder already runs, waits until Docker removed it and then removes once more

## [18]-[KEEP_READINESS_LIFETIMES]

`keep` states how a continuously running thing is kept, and a lifetime states when a container stops existing.

### [18.1]-[KEEP]

`keep` is a field of a daemon and of a container, and an app process holds its `ready` and `stop` alone. Instances hold none, each member's container taking the catalog's own values. Fields and their defaults:

| [INDEX] | [FIELD]    | [VALUES]                                                          | [DEFAULT]                                              |
| :-----: | :--------- | :---------------------------------------------------------------- | :----------------------------------------------------- |
|  [01]   | `start`    | `'boot'`, `'login'`, `'manual'`                                   | Per kept thing                                         |
|  [02]   | `restart`  | `'never'`, `'on-failure'`, `'always'`                             | Per kept thing                                         |
|  [03]   | `attempts` | Count, or `'unlimited'`                                           | `'unlimited'`                                          |
|  [04]   | `ready`    | `{ http }`, `{ tcp }`, or `{ exec }` with `within`, or `'notify'` | Ready once started; `within` 60 seconds                |
|  [05]   | `stop`     | `{ signal, within }`                                              | Supervisor's signal, `TERM` or the image's; 10 seconds |

Defaults per kept thing:

| [INDEX] | [KEPT_THING]                 | [START]                                         | [RESTART]  | [CONSUMER_PASSES]                 |
| :-----: | :--------------------------- | :---------------------------------------------- | :--------- | :-------------------------------- |
|  [01]   | Declared daemon              | Login under user scope, boot under system scope | On failure | Its `command`                     |
|  [02]   | Docker on a Mac              | By the engine on first use, or at login         | Always     | Size of the guest, start at login |
|  [03]   | Docker Engine on Linux       | Boot                                            | Always     | Nothing                           |
|  [04]   | Stable or expiring container | Boot                                            | Always     | Its image                         |
|  [05]   | Part instance in a container | Boot                                            | Always     | Nothing                           |
|  [06]   | App process                  | Boot                                            | Always     | Nothing                           |
|  [07]   | Worker process               | Boot                                            | Always     | Stop time for work in progress    |
|  [08]   | Ephemeral container          | Manual                                          | Never      | Lifetime                          |

- `stop.within` reaches Docker, launchd, and systemd in whole seconds rounded up, a day counting 24 hours, since each counts seconds
- `apply` creates a `'manual'` container, an ephemeral one among them, and leaves it stopped
- `apply` writes a `'manual'` daemon's files without loading them, its property list on a Mac in the engine's `daemons` folder
- `'manual'` daemon whose job a person started is reloaded under its new bytes from that folder, with no `enable`
- Job left running on bytes no file holds would read as unchanged
- Any change converges by restart, and update behavior is no field
- Backoff is no field: a flat 10 seconds under launchd, `RestartSteps=` and `RestartMaxDelaySec=` under systemd
- Docker's backoff doubles from 100 ms to a minute
- Continuous liveness is not offered: launchd has none, and Docker restarts no unhealthy container
- `systemd`'s `WatchdogSec=` reaches only a program that sends `WATCHDOG=1`
- Daemon takes no schedule either, since a schedule inside a program is the worker's cron
- Sockets handed over by a supervisor are not offered, since launchd and systemd pass them by protocols a program must implement

### [18.2]-[SUPERVISORS]

What each field becomes under each supervisor:

| [INDEX] | [FIELD]    | [SUPERVISOR] | [WRITTEN_AS]                                                                                         |
| :-----: | :--------- | :----------- | :--------------------------------------------------------------------------------------------------- |
|  [01]   | `start`    | `launchd`    | Domain and folder for boot against login, `RunAtLoad` always; `'manual'` keeps its list in `daemons` |
|  [02]   | `start`    | `systemd`    | `reenable` under `WantedBy=`, and no `[Install]` section for `'manual'`, which stays unlinked        |
|  [03]   | `start`    | Docker       | `'boot'` is the restart policy starting it with Docker's daemon, `'manual'` a container left stopped |
|  [04]   | `start`    | Cluster      | On apply                                                                                             |
|  [05]   | `restart`  | `launchd`    | `KeepAlive` absent, `{ SuccessfulExit: false }`, or `true`                                           |
|  [06]   | `restart`  | `systemd`    | `Restart=` with `RestartSec=100ms`, `RestartSteps=10`, and `RestartMaxDelaySec=1min`                 |
|  [07]   | `restart`  | Docker       | `no`, `on-failure`, or `unless-stopped`                                                              |
|  [08]   | `restart`  | Cluster      | Always for a workload controller, else a Pod's `restartPolicy`                                       |
|  [09]   | `attempts` | `launchd`    | None, its 10 second `ThrottleInterval` alone                                                         |
|  [10]   | `attempts` | `systemd`    | `StartLimitIntervalSec=0`, or `StartLimitBurst=` with `StartLimitIntervalSec=infinity` for a count   |
|  [11]   | `attempts` | Docker       | `on-failure:N` alone                                                                                 |
|  [12]   | `attempts` | Cluster      | `tend` deletes a Pod whose `restartCount` reached it                                                 |
|  [13]   | `ready`    | `launchd`    | Probed by the engine                                                                                 |
|  [14]   | `ready`    | `systemd`    | `Type=notify` with `TimeoutStartSec=60` for `'notify'`, else `Type=exec`, probed by the engine       |
|  [15]   | `ready`    | Docker       | `{ exec }` a health check, `{ http }` and `{ tcp }` probed by a helper container                     |
|  [16]   | `ready`    | Cluster      | Startup probe for `within`, and a readiness probe                                                    |
|  [17]   | `stop`     | `launchd`    | `ExitTimeOut`, `TERM` then `KILL` alone                                                              |
|  [18]   | `stop`     | `systemd`    | `KillSignal=` and `TimeoutStopSec=`                                                                  |
|  [19]   | `stop`     | Docker       | `StopSignal` and `StopTimeout`                                                                       |
|  [20]   | `stop`     | Cluster      | `within` as the termination grace period, `signal` as `lifecycle.stopSignal`                         |

- `launchd`'s `KeepAlive` implies `RunAtLoad`, so a `'manual'` list sits outside the folders launchd loads, and a start is `bootstrap` of its path
- `systemd`'s own start limit is 5 starts in 10 seconds, so `'unlimited'` writes `StartLimitIntervalSec=0`, and a count includes manual starts
- Docker has one setting for start and restart, so a container started at boot restarts always, which is a container's default
- Docker's `on-failure` does not restart a container when the daemon restarts, and `no` never starts one
- Under a cluster `apply` waits on a rollout's progress deadline

### [18.3]-[REFUSALS]

Values a supervisor cannot honor are refused at planning as `Unhonored`, naming its thing, its field, and that supervisor:

| [INDEX] | [FIELD]    | [REFUSED]                                                                                                    |
| :-----: | :--------- | :----------------------------------------------------------------------------------------------------------- |
|  [01]   | `start`    | `'boot'` under user scope, `'login'` under system scope, `'login'` on a container or under a cluster         |
|  [02]   | `start`    | `'boot'` on a container whose `restart` is not `'always'`                                                    |
|  [03]   | `restart`  | Anything but `'never'` on an ephemeral container, since `AutoRemove` and a restart policy exclude each other |
|  [04]   | `attempts` | Count on a Mac, and a count on a container whose `restart` is not `'on-failure'`                             |
|  [05]   | `ready`    | `'notify'` off systemd                                                                                       |
|  [06]   | `ready`    | `{ http }` naming no port on a row that states none, a daemon among them                                     |
|  [07]   | `within`   | `{ exec }` `within` on a container under 1 ms or past 2^53 − 1 nanoseconds                                   |
|  [08]   | `signal`   | Signal other than `TERM` on a Mac                                                                            |

- Daemon row holds no port, and an image's exposed port is known only after a pull, past planning
- Docker refuses a health check duration between 0 and 1 ms at create
- Health check counts nanoseconds, and `serde_jcs` refuses an integer past 2^53
- Daemon under a cluster keeps every field, a systemd unit on its node

### [18.4]-[READINESS]

`ready` is a start gate at `apply`: each container `apply` creates or recreates and starts, and each daemon it loads or reloads, is waited on until its probe passes or `within` ends. Container whose `ready` is `{ http }`, `{ tcp }`, or absent states no `Healthcheck`, so its image's own check runs as its author wrote it, since only `{ exec }`'s gate reads a health status and Docker restarts no unhealthy container.

`{ exec }` of a container is a Docker `CMD` health check, since `CMD` runs in an image with no shell:
- `start_period` is `within`, `start_interval` 1 second, `interval` 30 seconds, `timeout` 5 seconds, and `retries` 3
- Start interval decides how soon a start is seen
- `apply` waits on `healthy` until `within` ends, and fails at once as exited where the container stops with no restart under way
- Its wait reads the container's `start`, `die`, and `health_status` events from its `StartedAt` and inspects it at each, polling nothing

`{ http }` and `{ tcp }` of a container are probed by one helper container the engine runs in the probed container's network namespace, `NetworkMode` `container:<name>`. Probes through a published port pass with nothing listening, since Docker's port proxy accepts a connection before it reaches the container. Helper needs nothing of the image, changes nothing of the probed container, reaches an image with no shell and a server bound to loopback, and reads a closed port as closed.

- Helper's image is `quay.io/curl/curl` 8.23.0, pinned by digest in `planner`'s probe module, the digest Docker Hub also holds
- Helper is labelled `zirbana.project=helper`, as every short-lived helper container of the engine is, and logs as every container does
- Helper states its own end as `zirbana.time` of its gate's `within`, so `tend` removes it only once that end has passed, whatever `within` states
- `plan` names a `Pull` of its image at that digest for each container `apply` creates and starts
- `{ http }` runs `curl --globoff --fail --silent --output /dev/null --max-time 1 http://127.0.0.1:<port><path>`
- `curl` reads `[`, `]`, `{`, and `}` of a path as a glob unless `--globoff` is passed
- `{ tcp }` runs BusyBox's `nc -z -w 1 127.0.0.1 <port>` of the pinned image
- `{ http }` passes on an answer below 400 with no redirect followed, and `{ tcp }` on a connection the probed container's own socket accepts
- `{ http }` probes over HTTP alone, since its value holds a port and a path and no scheme
- `{ http }` naming no port uses the `port` of its container or app process
- Resolved `ready` holds that port in its `{ http }`, so no probe after resolution lacks one

Every helper runs `sh -c 'end=$(($(date +%s)+$0)); until "$@"; do code=$?; [ $(date +%s) -lt $end ] || exit $code; sleep 1; done' <seconds> <probe>...`, `<seconds>` being what is left of its gate's `within` in whole seconds rounded up, and passes on exit 0. Engine writes each helper as it starts one, so a helper made again late in a gate loops no longer than the gate. It exits with its probe's last code, 22 on an answer of 400 or more, 7 on a refused port, and 1 where `nc` finds nothing listening. Neither curl's own retries nor BusyBox's `timeout` serve: curl counts the timeout by which `telnet://` passes as transient, curl exits 0 on a 503 whose `Retry-After` outlasts `--retry-max-time`, and `timeout` cannot end a loop it runs as PID 1.

Engine starts the helper, waits on it with `condition=not-running`, reads its exit alone, and removes it by one call on every path out of its start, a failed start and a probed container that exits first among them:
- It watches the probed container through `wait_container` beside the helper
- Wait after a start Docker answered finds the helper running or exited and answers its code, so no order of helper and probed container holds
- `not-running` answers 0 at once only for a container never started
- Helper with `AutoRemove` is gone once it exits, so a wait reaching Docker after it finds no container, and the engine removes it itself
- Helper keeps retrying in the namespace of a removed container, so the probed container's exit ends the gate
- Helper start Docker refuses with 409 finds the probed container exited
- Probed container its restart policy brings back during its gate is still starting
- Its helper is then made again in the namespace of its new run for what remains of `within`, so the gate ends at `within`

Daemon runs on its host, outside Docker, and the engine probes it itself on that host's loopback:
- It tries `127.0.0.1` then `[::1]`, on a machine through a channel of the machine's connection
- `{ tcp }` is a TCP connect, and `{ http }` an HTTP/1 `GET` through `hyper` under the rule of a container's `{ http }`
- `{ exec }` runs under the daemon's scope along its default `PATH`, ready on exit 0
- Tries start each second, or at once after a try that outlasted one, until one succeeds or `within` ends
- Each try is bounded by what remains of `within`, and by at least a second
- Daemon that closes once it answered still reads as answered
- `apply` waits so on each daemon it loads or reloads under launchd, as part of the change that loads it
- Under systemd a probed daemon's unit runs `ExecStartPost=+:<copy> probe [--system] <name> "<ready JSON>"` with `TimeoutStartSec=infinity`
- That probe is the engine's hidden command, bounded by `within`, so every start systemd makes, a restart by its policy included, waits on it
- Failed probe fails the start and systemd's restart policy runs, and `apply` adds no wait of its own on systemd
- `+` runs a system daemon's probe as root, so an `{ exec }` probe naming a `user` runs as `apply`'s `sudo` ran it
- Engine upgrades rewrite every probed unit, since its line names the copy of its version, so each such daemon reloads once
- Daemons launchd restarts are not probed again, since launchd runs nothing after a start
- `'notify'` takes no wait of the engine, since systemd waits on it

Start gate that fails leaves its thing as it is and fails `apply`, since Docker restarts no unhealthy container and a removed container leaves no logs to read:
- Container's failure names it and `keep.ready`, with its probe's exit code, its exit before the probe passed, or no `healthy` within its `within`
- Daemon's failure names it as unavailable, with its port, its time, and its last try's answer or failure

### [18.5]-[LIFETIMES]

Lifetimes state when a container stops existing:
- Ephemeral: removed when it stops or when its session's last connection closes
- Expiring: removed after a stated time, which `renew: 'activity'` can renew
- Stable: removed by a stated act of a person alone

Lifetime belongs to an instance, never to a category, so one catalog member serves deploy, sandbox, session, and test:

| [INDEX] | [KIND]                                 | [LIFETIME]                       | [ENDS_WHEN]                          |
| :-----: | :------------------------------------- | :------------------------------- | :----------------------------------- |
|  [01]   | Account resource                       | Stable                           | Never, its removal is refused        |
|  [02]   | Machine                                | Stable                           | Its row removed and retired          |
|  [03]   | Part instance                          | Stable                           | Its row marked retired               |
|  [04]   | App release                            | Stable                           | Next release replaces it             |
|  [05]   | Sandbox                                | Expiring, or stable              | Its time, or by hand                 |
|  [06]   | Development part, telemetry of `local` | Ephemeral container, kept volume | Session end                          |
|  [07]   | Fixture                                | Ephemeral                        | Block end, or last connection closed |

- `instance` takes no `lifetime`, and an instance's lifetime is the one the act that creates it gives
- Part instance is stable, and removing a stateful row never deletes data
- State units follow lifetimes, since a plan for one unit cannot destroy things of another
- Rows [05] to [07] never enter a backend's state unit, so a failed test or a closed editor changes none
- Declared container is stable unless it states a lifetime
- Ephemeral container starts by a stated act alone and never restarts, since removal at its stop excludes a restart and a start at boot
- `apply` creates an ephemeral container of `local` stopped with Docker's `AutoRemove`, so its stop removes it with no sweep
- Stated act starts an ephemeral container, and the session that act opens holds it
- Lifetimes apply to containers, and a declared daemon has none: it ends when its row is removed

### [18.6]-[EXPIRY]

Expiry sits in labels and one marked file per container, which `tend` sweeps on each host:
- Policy and first deadline are labels, which Docker fixes for a container's life
- Those labels are `zirbana.lifetime`, `zirbana.renew`, `zirbana.time`, and `zirbana.deadline`
- Renewed deadline is the file `deadlines/<container ID>` of the engine's folder on its host, `{ "deadline": <RFC 3339>, "received": <bytes> }`
- That file holds the deadline and the bytes received when a sweep last wrote it, and is written by rename
- Deadline file outranks its label, and a lost file falls back to the label, so a loss fails toward removal
- Sweep removes each expiring container past its deadline, and one with no readable deadline label and no deadline file, its deadline taken as past

Create's deadline is now plus its time, and `planner` takes it as an argument, reading no clock itself: its caller passes the instant it adds the time to. Recreate sets the deadline then in force as its new label, so a recreate for a changed configuration never extends a lifetime. Recreate whose held `zirbana.deadline` is absent or no RFC 3339 instant takes a create's deadline, since an absent label marks a container made expiring from stable and an unreadable one another writer.

What renews an expiring container under `renew: 'activity'`, both read with no agent inside the container:
- Act through the engine: `connect`, `exec`, or `logs`
- Traffic: the bytes it received over its networks, summed from a one-shot `stats`, exceeding its record's by more than 16 KiB between 2 sweeps
- Renewal moves a deadline to the later of itself and now plus the stated time, Coder's rule as Coder's source states it
- Renewal is written only when it moves the deadline by more than 5% of that time, which keeps writes few

Traffic is counted so:
- First sweep with no deadline file records the label's deadline and those bytes, and renews nothing
- Count below the record is recorded as a new baseline under the record's deadline, since a restart starts its counters again
- Container with no `zirbana.time` label, no network in its `stats`, or a sample lacking a network's received bytes renews by no traffic
- Such a container records nothing, since a partial sample would set a false baseline
- Received bytes alone count, since a container that polls out would renew itself on sent bytes
- Idle container on a bridge takes tens of bytes every few minutes and about a kilobyte as its interface comes up
- Bytes that merely differ would so renew it at nearly every sweep

## [19]-[DAEMONS_AND_TEND]

Daemons are programs a host's own supervisor runs directly: launchd on a Mac, systemd on Linux. The engine writes every supervisor file itself, keeps its own files in one folder per scope, and runs one timer of its own, `tend`, that sweeps what no command is left to remove.

### [19.1]-[ENGINE_FOLDER]

Engine files sit in `~/.zirbana` under user scope and in `/var/lib/zirbana` under system scope, on a Mac and on Linux alike. macOS holds `/var/lib` for root, and Lima's home and the session socket sit inside the folder, so one folder holds every file the engine owns but the programs a system supervisor runs, rows [01] and [04], which sit in `/usr/local/sbin/zirbana` under system scope:

| [INDEX] | [PATH]                                          | [HOLDS]                                                           |
| :-----: | :---------------------------------------------- | :---------------------------------------------------------------- |
|  [01]   | `engine/<version>/zirbana`                      | Engine's own copy, which every own job runs                       |
|  [02]   | `daemons/<name>.env`                            | Variables of a systemd daemon, mode 0600                          |
|  [03]   | `daemons/<name>.plist`                          | Property list of a launchd daemon whose `start` is `'manual'`     |
|  [04]   | `daemons/<name>/<file>`                         | Uploaded `binary` of a daemon, mode 0755                          |
|  [05]   | `logs/<name>.log`, `.1` and on                  | Output of a job, and its rotated copies                           |
|  [06]   | `logs/session.log`                              | Report of the session process                                     |
|  [07]   | `deadlines/<container ID>`                      | Renewed deadline of an expiring container                         |
|  [08]   | `session/<version>.sock`, `.lock`, `.sock.lock` | Socket of the session process, its lock, and its socket's lock    |
|  [09]   | `fixture/<instance>.lock`                       | Lock under which a test run's fixture server is made              |
|  [10]   | `store/<backend>.json`, `.lock`                 | Store record of the file form, and its lock                       |
|  [11]   | `lima/`, guest `zirbana`, `bin/limactl`         | Lima's home and program on a Mac                                  |
|  [12]   | `lib/install.sh`                                | Docker's pinned install script, which the guest's file provisions |
|  [13]   | `readings/<key>`                                | Reading of a base's closure, under the key of its files and image |
|  [14]   | `roots/<digest>`                                | Path of a definition root that app files were written from        |
|  [15]   | `snapshots/<digest>`                            | Git repository of a walked folder that is no repository           |
|  [16]   | `store/<backend>.local.lock`                    | Lock `up` holds from its first Docker read through its shares     |
|  [17]   | `tend.lock`                                     | Lock one sweep holds, which a second sweep leaves to it           |

Lima's home sets a limit on the user's home:
- Planning refuses a Mac home whose resolved path passes 55 bytes, where a command acts on the guest
- Refusal reads "home `<path>` is `<n>` bytes, past the 55 bytes Lima's guest sockets under `~/.zirbana/lima` allow"
- Command that needs no Docker and finds no guest running acts on none, so it makes none and refuses no home
- Lima 2.3 refuses a guest whose `<LIMA_HOME>/<name>/ssh.sock` with 17 spare bytes reaches the 104 bytes of a macOS socket path
- Lima reads `LIMA_HOME` through its links first, so a short link to a longer folder is refused as the longer one
- Home given as `--home` or `HOME` drops `//`, `.`, and a trailing `/`, so one folder takes one name of its timer

### [19.2]-[JOBS_AND_DOMAINS]

Names of jobs:
- Daemon is `zirbana.<backend>.<environment>.<name>`, as launchd label and as systemd unit name
- Own job is `zirbana.<word>`, named by one function: the timer `zirbana.tend.<hash>` and the guest's agent `zirbana.lima`
- Own job belongs to no backend or environment, and its name never matches a daemon's prefix
- Removal lists supervisor files by the prefix `zirbana.<backend>.<environment>.` and never by `zirbana.` alone
- Held file belongs to that prefix's name and the first word after it with no dot, where that word is a `Name`
- Own jobs share the shorter prefix, a rotated log holds more than one extension, and `zirbana.<backend>.<environment>.plist` names no daemon

Folders and domains:

| [INDEX] | [HOST] | [SCOPE]  | [FOLDER]                 | [DOMAIN]                                               |
| :-----: | :----- | :------- | :----------------------- | :----------------------------------------------------- |
|  [01]   | Mac    | `user`   | `~/Library/LaunchAgents` | `gui/<uid>` for the console's owner, else `user/<uid>` |
|  [02]   | Mac    | `system` | `/Library/LaunchDaemons` | `system`                                               |
|  [03]   | Linux  | `user`   | `~/.config/systemd/user` | User manager, `WantedBy=default.target`                |
|  [04]   | Linux  | `system` | `/etc/systemd/system`    | System manager, `WantedBy=multi-user.target`           |

- User owns the console when the `MetadataExt::uid` of `/dev/console` equals `rustix::process::getuid`
- User reached over SSH has no login session for `gui/<uid>`, and Homebrew reaches the same rule through its SSH and console checks
- User-scope property list states `LimitLoadToSessionType` as `Aqua` and `Background`, so it loads in `gui/<uid>` and `user/<uid>` alike
- System-scope property list states `System`, since `bootstrap` in `system` refuses a list naming `Aqua` or `Background` with exit 5
- `launchctl bootstrap user/<uid>` refuses a list with no session type with exit 5
- Property list of a daemon whose `start` is `'manual'` sits in the engine's `daemons` folder, which no domain loads at login or boot
- `start: 'boot'` of a user-scope daemon is refused on Linux as on a Mac, and the engine turns on no lingering
- Lingering starts every user unit under `default.target` at boot with no session open, which makes each `'login'` daemon a boot daemon
- Each scope's systemd is read only where its manager runs: `/run/systemd/system` and `/run/user/<uid>/systemd/private` mark each
- Both launchd domains are listed by `launchctl print <domain>` with no `sudo`, each label under the prefix read from its `services` section
- `sudo` reads the status of a listed system label alone, and every read of systemd (`show`, `list-units`, `is-active`, `is-enabled`) runs with none

### [19.3]-[DAEMON_FILES]

Consumers state values of these fields and never name a supervisor, a unit file, or a property list, and a daemon declared with `command` alone is complete. Fields of a daemon beside `keep`, and what each becomes:

| [INDEX] | [FIELD]   | [DEFAULT]                              | [LAUNCHD]                        | [SYSTEMD]                                 |
| :-----: | :-------- | :------------------------------------- | :------------------------------- | :---------------------------------------- |
|  [01]   | `command` | Required                               | `ProgramArguments`               | `ExecStart=`                              |
|  [02]   | `binary`  | Present on its host                    | Copy in `daemons/<name>/`        | Copy in `daemons/<name>/`                 |
|  [03]   | `scope`   | `'user'` on `local`, else `'system'`   | Domain and folder                | Manager and folder                        |
|  [04]   | `env`     | `PATH` alone                           | `EnvironmentVariables`           | `EnvironmentFile=`                        |
|  [05]   | `cwd`     | Scope's engine folder                  | `WorkingDirectory`               | `WorkingDirectory=`                       |
|  [06]   | `user`    | Root under system scope, else the user | `UserName`                       | `User=`                                   |
|  [07]   | `limits`  | None                                   | `NumberOfFiles`, soft and hard   | `MemoryMax=`, `CPUQuota=`, `LimitNOFILE=` |
|  [08]   | `after`   | None                                   | None                             | `After=`, `Wants=`                        |
|  [09]   | `logs`    | `{ maxSize, maxFiles }`, 50 MB, 5      | Output paths, `ZirbanaLogs` keys | `append:` paths, `[X-Zirbana]` keys       |

Refusals, each naming the daemon, the field, and the supervisor or the rule:
- `memory` and `cpus` of `limits` on a Mac, `after` on a Mac, and `user` under user scope are `Unhonored` by the supervisor
- `files` of a system daemon on a Mac is refused, since launchd then sets `kern.maxfiles` and `kern.maxfilesperproc` for every process
- `files` above the user manager's hard limit under user scope on systemd is refused, since such a unit fails at start
  - That limit is `LimitNOFILE` of `user@<uid>.service` read where the user manager runs, `infinity` stating none and any other word refused
- Cycle of `after` is refused at check
- Program a supervisor would refuse or read as another is refused at `command[0]` as `Refusal::Value` under `Rule::Program`
  - Names with no `/` open with none of `-`, `@`, `:`, `|`, `+`, and `!`, which systemd strips as prefixes, and are none of `.`, `..`, and `;`
  - Paths open with `/` and end in none of `/`, `/.`, and `/..`, since systemd runs no relative path
  - Neither holds a control character, a quote, `\`, `*`, `?`, or `[`, a name past 255 bytes, or more than 1023 bytes, the path limit of macOS
- `cwd` other than a path from `/` with no `..` name inside the same lengths is refused at `cwd` under `Rule::WorkingDirectory`
  - Empty `WorkingDirectory=` reads as systemd's default, and systemd fails a unit whose folder is relative or holds `..`
- `cwd` under `~/Documents`, `~/Desktop`, or `~/Downloads` is refused at `cwd` under `Rule::WorkingDirectory` on a Mac
  - Such a job starts and launchd opens its log there, and TCC refuses the daemon's reads under those folders with `EPERM`
- Unqualified program that differs from its uploaded file's base name is refused at check as `Unhonored`, naming the program and `binary`
- Unqualified program its host holds nowhere along the daemon `PATH` is refused at planning as `Refusal::Unresolved`, naming daemon, program, and host

Each daemon's `command` decodes into one typed program and its arguments, the schema keeping a list of strings. The program's form decides the uploaded name it must match, the lookup along `PATH`, and the path from `/` the plan writes. A program enters only through that rule, since no crate but `document` builds either form, and every other crate matches it.

Programs and their path:
- Every daemon states `PATH` as `/usr/bin:/bin:/usr/sbin:/sbin` on a Mac and `/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin` on Linux
- Each is its supervisor's own search path, and the engine assumes no package manager of a consumer
- Supervisor driver finds an unqualified program of a present `binary` at planning, on its host, along that `PATH`
- Plan writes it as the first folder of that `PATH` holding an executable file of its name
- Uploaded `binary` keeps its file's base name, and its program is written as `daemons/<name>/<file>` of its scope's engine folder
- `binary: file(...)` is copied there at mode 0755, since a unit cannot point into a project's packages, and a removal takes `daemons/<name>`
- With SELinux enforcing, as on Fedora and AlmaLinux, systemd refused a system unit that program under `/var/lib`, labelled `var_lib_t`, at step `EXEC` with `Permission denied`
- System scope's copies sit under `/usr/local/sbin/zirbana`, since a folder made there takes `bin_t` from its parent, the type `init_t` runs, and `/usr/local` stays writable where `/usr` is read-only
- Uploaded copy whose SHA-256 differs from its source is stale, and a stale copy reloads its daemon

Variables and defaults:
- Daemon's variables reach it in a file of mode 0600: its property list on launchd, and `daemons/<name>.env` on systemd
- Unit holds no variable and is written at 0644, and systemd's `LoadCredential=` is not used, since launchd has no credential store
- Rule of no group or world write in launchctl permits mode 0600
- `env` is text alone, and a daemon holds no secret of this product: a program that needs a token reads its own
- Stated `PATH` replaces the default
- `env`, `cwd`, and `user` stay absent through the resolver, and the file writers set default `PATH`, the scope's engine folder, and no user key
- Each supervisor reads no user key as root under system scope and as the session's user under user scope

Property lists are XML from `quick-xml`'s writer over a typed job record, as `plutil -convert xml1` writes them:
- XML declaration, Apple's PLIST 1.0 doctype, and a root `<dict>` at column 0, indented by tabs
- `&`, `<`, and `>` alone escaped, `"` and `'` raw as `plutil` writes them, and a carriage return raw
- Every dictionary in byte order of its keys, and a final newline
- `RunAtLoad` is always true, and the `plist` crate is not used, since it requires `time`, a crate the workspace bans

Units write values in the forms systemd reads:
- Times as whole seconds, sizes as bytes, and a signal as `SIG` and its name, since systemd reads a bare number as seconds and `M` as 1024²
- Each daemon of `after` as `After=` and `Wants=` of `<name>.service`, since systemd drops a dependency with no suffix
- Unit whose `ready` is not `'notify'` is `Type=exec`, which fails `systemctl start` when the binary cannot run
- `limits.cpus` writes `CPUQuota=` at 100% per processor, and `limits.files` writes `NumberOfFiles` soft and hard on launchd
- Soft limit above its hard one fails, so both take one value

Text in a unit is quoted by where systemd reads it:

| [INDEX] | [TEXT]                                                 | [WRITTEN_AS]                          |
| :-----: | :----------------------------------------------------- | :------------------------------------ |
|  [01]   | `ExecStart=` word or variable value outside a safe set | Double quotes, `\` and `"` escaped    |
|  [02]   | Line break or carriage return in a program or argument | `\n` and `\r`                         |
|  [03]   | Line break or carriage return in a variable value      | Raw inside its double quotes          |
|  [04]   | Empty argument, empty value                            | `""`, and a bare empty value          |
|  [05]   | Program or argument                                    | `%` as `%%`, and `$` as written       |
|  [06]   | Path or user directive                                 | `%` doubled, and a line break refused |

- Safe set is `A-Z a-z 0-9 _ . / : @ + , = -`
- Line breaks and carriage returns end a unit's line in systemd, which keeps both raw inside a double-quoted value
- Each `ExecStart=` opens with `:`, systemd's own switch against variable substitution, so a `$` reaches the program as written, as under launchd
- `%` in a command line still expands under systemd, and systemd reads the `:` ahead of a quoted program
- Specifiers in a path directive and a user directive expand under systemd

### [19.4]-[CHANGES]

Daemons hold no hash of their spec. The engine renders each wanted file, compares its bytes with disk, reads presence by status, and reloads every file it writes in the same step:
- Loaded job differs from its file only by a person's hand, which the byte comparison sees, and `launchctl list` prints no environment
- Unit whose `NeedDaemonReload` is set reads as holding other bytes, since systemd sets it by a file's stat
- Unit a drop-in under its scope's supervisor folder changes, as `systemctl edit` writes, reads as holding other bytes
- Reload runs `systemctl revert` first, which removes such a drop-in
- Daemon whose uploaded copy is stale reads as holding none of its files

Status of a job:
- On launchd: `launchctl list <label>`, where exit 113 is not loaded, `"PID" = n;` running, and `"LastExitStatus" = n;` a raw wait status
- Wait status `n` holds exit code `n >> 8` and signal `n & 0x7f`, and `print` is no stable interface where `list` prints a stable dictionary
- On systemd: `systemctl show` of `MainPID`, `ExecMainCode`, `ExecMainStatus`, `NeedDaemonReload`, and `DropInPaths`
- Main process is running, code 1 an exit of `ExecMainStatus`, codes 2 and 3 a signal of it, and code 0 with no process not loaded
- Unreferenced units that exited 0 are collected by systemd into the state of one never started
- `LoadState`, `ActiveState`, `SubState`, and `Result` decide nothing those properties do not
- Any other exit, code, or output with neither key fails the reading, naming the supervisor, the label, the exit, and the output

What the daemons plan holds for each name:

| [INDEX] | [ACT]       | [WHEN]                                                           |
| :-----: | :---------- | :--------------------------------------------------------------- |
|  [01]   | `load`      | Unloaded, and its `start` is not `'manual'`                      |
|  [02]   | `reload`    | Loaded, with a file of other bytes or none                       |
|  [03]   | `write`     | Unloaded, its `start` `'manual'`, with a file of other bytes     |
|  [04]   | `unchanged` | Loaded with its files, or `'manual'` and unloaded with its files |
|  [05]   | `remove`    | Held file or loaded job no wanted daemon of that scope has       |

- Held file of a wanted daemon's name at a path its wanted files lack, as after a change of scope, is a `remove` of that name
- Each change carries its scope, and a driver hands the planner the files of both scopes' folders under one name
- Removal in the wanted daemon's own scope comes before its change, which then plans from an unloaded job
- Loaded name under the prefix that no wanted daemon has and no held file holds is a `remove` in the scope listing it
- `launchctl print <domain>` and `systemctl list-units --all --output=json` list a job whose file is gone, which a listing of files never sees
- Removal on systemd takes the link `enable` made, since `disable` of a unit whose file is gone exits 1 and leaves the link
- Removals come first, then each daemon loads after those its `after` names
- Removals are one stage and each `after` rank one more: every change of a stage runs, and a failed stage reports each failure and stops the rest
- `load`, `reload`, and `write` remove `daemons/<name>` before they place an upload, so a daemon moved to a present program keeps no copy

Steps on launchd:
- `reload` and `remove` run `bootout` again while it exits 0 or 36, for at most the `ExitTimeOut` of the list held before the change and a second more
- Exits 3 and 113 mean gone, and a list holding no `ExitTimeOut` above zero takes the default stop time of 10 seconds
- Job leaves its domain only after `bootout` returns, and launchd kills a job the `ExitTimeOut` of its list after asking it to stop
- `load` and `reload` then write the files and run `bootstrap` of the list's path in its domain
- `enable` runs first only for a list in the supervisor's folder whose label `launchctl print-disabled` holds as disabled
- `enable` writes an override entry no command removes, and a fresh label's load leaves none
- Agent a person turns off under Login Items leaves its domain at once with no `print-disabled` entry, so its plan reads it unloaded
- `load` of such an agent runs `bootstrap`, which exits 0 and starts it while Background Task Management still holds it `disallowed`
- `remove` deletes its files and `daemons/<name>` first and runs `bootout` by label last, since launchd holds a loaded job in memory
- Job that boots out its own label is ended by `SIGTERM` before `launchctl bootout` returns, so a later deletion would never run

Steps on systemd:

| [INDEX] | [ACT]    | [COMMANDS]                                                                 |
| :-----: | :------- | :------------------------------------------------------------------------- |
|  [01]   | `load`   | `revert`, `daemon-reload`, `reenable`, `restart`                           |
|  [02]   | `reload` | `reset-failed` if failed, `revert`, `daemon-reload`, `reenable`, `restart` |
|  [03]   | `write`  | `revert`, `daemon-reload`, `reenable`, where its manager runs              |
|  [04]   | `remove` | `stop`, files and link deleted, `daemon-reload`, `reset-failed` if failed  |

- `stop` exiting 5 reads as a unit not loaded
- `reset-failed` runs on a unit `list-units` shows failed alone, since systemd 257 collects a unit that exits 0 at once and `reset-failed` of a collected unit exits 1
- `reenable` links a unit under `WantedBy=`, and a `'manual'` unit has no `[Install]` section, so it stays unlinked
- Every file is written to a staged file in its own folder at its mode and renamed into place, through `sudo` under system scope unless run as root

### [19.5]-[LOGS]

- Job's standard output and error both go to `logs/<name>.log` of its scope's engine folder, `<name>` being the job's name
- `tend` rotates the file once its length passes the limit `logs: { maxSize }` states, on Linux as on a Mac
- Rotation moves each rotated copy up one, copies the file to `.1`, and truncates it in place, keeping `maxFiles` less one rotated copies
- `logs/session.log` rotates the same way at the default `logs`, and no sweep removes it
- Rotation keeps each line once and in order, losing only what a daemon writes between the copy's end and the truncation, as `logrotate` states of `copytruncate`
- Both launchd and systemd open the file once, before exec and with `O_APPEND`, so a rename would leave the daemon writing to the old file
- Truncated file takes the next write at its start
- Caps of journald cover a whole journal and no single unit, so a per-daemon limit holds on both supervisors only as a file
- Document holding `logs: { max }` is refused as an unknown field

Each log limit is written into its daemon's own supervisor file and read there alone:
- Unit holds `LogsMaxSize=<bytes>` and `LogsMaxFiles=<count>` in a section `[X-Zirbana]`, which systemd ignores as an `X-` section
- Property list holds the integer keys `ZirbanaLogsMaxSize` and `ZirbanaLogsMaxFiles` in its root dictionary, and launchd loads and runs a list holding an unknown key
- Value that reads as no count above zero states no limit, and a key under `EnvironmentVariables` or held as text states none
- Changed limit is drift that `apply` rewrites, since the file is compared byte for byte
- `tend` reads no definition and reads those files already, as logrotate and newsyslog read a limit from a file installed beside the job

### [19.6]-[TEND]

`tend` is a timer the supervisor driver writes, outside the daemon kind: a daemon has no schedule field, and a native timer catches up a missed run. It is why no resident agent is needed for expiry or for what a crashed session leaves.

Where it runs:
- User agent on a Mac and a user timer on a Linux developer computer, installed by `apply` of `local` and by `up`
- System timer in the baseline of each machine, running `tend --system` over `/var/lib/zirbana` and the system's supervisor folders
- System timer on a developer computer too, installed by `apply` of `local` where a daemon of the definition is of system scope, so a user-only apply needs no `sudo`
- User timer runs `tend --home <home>` over that home's engine folder, and only while its user's manager runs
- `Persistent=true` catches up a run missed while a computer was off, and launchd one missed while it slept
- `session serve` installs neither the copy nor the timer
- On an environment's machines the system timer renews each certificate inside the window ACME Renewal Information gives

Its files:

| [INDEX] | [HOST] | [FILES]                          | [SCHEDULE]                                           | [PRIORITY]                         |
| :-----: | :----- | :------------------------------- | :--------------------------------------------------- | :--------------------------------- |
|  [01]   | Mac    | `<name>.plist`                   | `StartCalendarInterval` at minutes 0, 15, 30, and 45 | `LowPriorityIO`, `Nice` 1          |
|  [02]   | Linux  | `<name>.timer`, `<name>.service` | `OnCalendar=*:0/15`, `Persistent=true`               | `Nice=1`, `IOSchedulingClass=idle` |

- `<name>` is `zirbana.tend.` and the first twelve hex digits of the SHA-256 of the engine folder's path
- Engine folders of one user each hold a timer of their own, where one label per user would make each reload the other's
- Its program is `/bin/sh -c` of a fixed line that runs the engine's own copy, `engine/<version>/zirbana tend`, where that copy exists, and its service is `Type=oneshot` with no `[Install]`
- Where the copy is gone, as once a person deletes the engine folder, the line deletes the timer's files first and unloads its job last
- Engine folder a person deletes then leaves no job, no file in the supervisor's folder, and no folder, with no command run
- Words after the line are the paths and names the engine writes, passed as the shell's positional parameters, so no path is quoted for a shell
- On launchd they are the label, the list, the log, the `logs` folder, the engine folder, and the copy
- On systemd they are the timer unit, `--user` or `--system`, the timer, the service, its `timers.target.wants` link, and the copy
- On launchd the line deletes the list and the log, runs `rmdir` of the `logs` folder and the engine folder, and ends with `launchctl remove <label>`
- Launchd makes the `logs` folder for the log before the exec, so `rmdir` removes each folder only where empty
- `launchctl remove` acts on the domain its caller runs in, `gui/<uid>`, `user/<uid>`, or `system` as root, so the line names no domain
- On systemd the line deletes both files and the link, then stops the timer and runs `daemon-reload`
- Line stopped midway on systemd leaves the timer running, and its next start finishes the removal
- No supervisor key removes a job's own file: `PathState`, `WatchPaths`, and `QueueDirectories` start a job, and `ConditionPathExists=` and `ExecCondition=` skip a start while the timer stays enabled and its files stay
- On a Mac its output goes to `logs/<name>.log` through both output keys, and its list states the default log limit, so a sweep rotates its own log
- Sweeps every 15 minutes keep a one-hour lifetime from running for 2 hours, as an hourly sweep would let it
- Apple's own periodic sweep `com.apple.newsyslog` states `LowPriorityIO` and `Nice` beside its `StartCalendarInterval`

Install by `apply` of `local` and by `up`:
- Each writes the engine's own copy and the timer's files wherever either differs from what it writes, the copy before the timer
- `plan` names them after the guest as `engine <version> <scope>: write|unchanged` and `timer <name>: load|reload|write|unchanged`, one copy and one timer per scope
- Copy is written by rename at mode 0755 where its bytes differ from the running engine's, so a run reads the old bytes or the new
- Timer loads where unloaded, and reloads where loaded with a file of other bytes or none
- Where no supervisor of its scope runs, as on a Linux computer with no user manager, its files are written and nothing is loaded
- Where no supervisor of the user's scope runs, `apply`, `up`, and `exec` sweep the user's engine folder before they act
- `plan` changes nothing and `emit` reads no engine folder, so neither sweeps
- `session serve` answers its start within its caller's bound, and `session attach` runs once per test process, so neither sweeps
- Command's sweep logs each of its failures and the command acts, since it stands in for a timer whose failure stops no command
- Machine's baseline installs the system timer the same way

On systemd the driver loads a change whose files hold a `.timer` by `daemon-reload` and `enable --now` of the timer, reloads it by `daemon-reload` and `restart` of the timer, and removes it by `disable --now` of the timer. It never enables or restarts the `.service` a timer starts, since `systemctl enable` of a unit with no `[Install]` exits 0 with a notice, so steps on the service run one sweep and leave the timer inactive.

Each sweep takes `tend.lock` of the engine folder by `File::try_lock`, and a sweep that finds it held logs it and exits 0, so no log is rotated by sweeps at once.

Each sweep trims the engine folder first, whatever Docker answers:
- It removes each `engine/<version>` whose copy no file under `zirbana.` in the supervisor folder or the `daemons` folder names
- List names a copy by any word of its `ProgramArguments`, and a unit by any word of its `ExecStart=` or `ExecStartPost=`
- Entries of `engine` whose name starts with `.` are no copies, so a staging folder there stays
- It rotates each daemon's `logs/<name>.log` past the limit its supervisor file holds
- It removes `logs/<name>.log` and each rotated copy once no file of its scope's supervisor folders names `<name>`
- It removes each `roots/` entry whose path no longer exists
- Entry of `roots/` whose name starts with `.` is a staging file, removed once last modified before the previous sweep
- It removes each `snapshots/` repository whose `core.worktree` folder no longer exists
- Entry with no `config` or no `core.worktree` is a staging folder, removed once last modified before the previous sweep, so a snapshot being made stays
- Removal of a daemon deletes only supervisor files and no peer removes a log, so the sweep is the one reader of both
- Computer whose Docker does not run still has its logs rotated and its old copies removed
- Socket that is absent or refuses a connect is a Docker that does not run, logged and no failure, and its objects wait for a later sweep
- Socket that exists and cannot be used fails `zirbana tend` after the trim, while a command's sweep before it acts logs it and trims alone
- That command then regroups under `sg docker` or installs Docker, and its next run sweeps Docker again

It then reads Docker at the engine's endpoint:
- It renews each expiring container that renews by activity from the bytes it received
- It reads every container labelled `zirbana.lifetime=expiring`, whatever its backend, and removes each past its deadline
- Container's deadline is its file in `deadlines/` where one is held, else its label, and a container with neither is past
- It removes each object labelled `zirbana.session` whose engine holds neither `session/<version>.sock.lock` nor `session/<version>.lock`, each tried shared and released at once
- Session process holds its socket's lock from start to bind and from idle to exit, its own lock between, so one starting or ending is live
- Object labelled `zirbana.session` with no `zirbana.engine` is kept, since the engine writes both labels on every session object
- Object's `zirbana.engine` names the one socket that owns it, `session/<version>.sock`, so no label of a creator process is needed
- It removes each container labelled `zirbana.project=helper` whose creation plus its `zirbana.time` falls before the previous sweep
- Helper with no readable `zirbana.time` ends at its creation
- Containers go by force with their anonymous volumes, then networks, then volumes
- Failed renewal ends no sweep: every container is still judged and removed, and each renewal's failure joins the report
- Deadline file that does not decode is reported, and its container falls back to its label
- Every failure is reported in order (the trim, the Docker half, an unusable socket), and the run exits with the first one's status

After its removals a sweep removes each file of `deadlines/` whose container ID no expiring container it keeps holds:
- File of a container this sweep removes goes in the same sweep
- File earlier than its container's label stays in force, since a recreate writes the deadline then in force as its label
- Files are named by their container's ID, so a later container of the same name never takes an old deadline

## [20]-[LOCAL_DEVELOPMENT]

On this computer, `up` and `exec` run an app's parts as development parts, a person runs each app through `exec`, and one detached session process per user removes what a session or a test run leaves.

### [20.1]-[UP]

`zirbana up` starts the parts the apps need, makes their shares, writes each app's file, and runs no app process. A person runs each app through `exec` with that app's own command, since no other command runs an app outside its image:
- `up` and `exec` plan `local`'s declared containers beside the parts, so the plan removes none of them as no row's
- `up` installs the engine's own copy and the `tend` timer as `apply` of `local` does, before it starts any part
- `up` runs in the foreground until `INT` or `TERM`, holding one connection to the session process under the label `<backend>.local`
- Its development parts end 10 seconds after the last `up` or `exec` of that label closes, their volumes kept
- `exec` shares an `up`'s parts, and no act removes parts a background `up` leaves, so `up` stays in the foreground
- Session process that closes the connection ends `up` with an error
- Processes of `local` that state one `port` are refused at planning as `Duplicate` of that port, naming each, since `exec` runs each here

Each `up` and `exec` retires a development share its store record holds and no app asks, when its instance next runs:
- Removed request leaves its share's access open until a command retires it, and its data stays
- Record keeps every share it held, as it keeps instances, so a share asked again logs in with its held password once re-enabled
- `up` starts no server for an instance no app wants

`up` prints, once its parts run:

| [INDEX] | [LINE]                                                                                   | [FOR]                  |
| :-----: | :--------------------------------------------------------------------------------------- | :--------------------- |
|  [01]   | `part <instance>: 127.0.0.1:<loopback> for port <port>`, each port joined by `, `        | Part publishing a port |
|  [02]   | `port <port> of part <instance> moved from <was>, which another process holds, to <now>` | Replaced port          |
|  [03]   | `file <path>`                                                                            | App file it wrote      |

People reach a part by its port, and a saved client fails on a replaced port until it is changed.

### [20.2]-[EXEC]

`zirbana exec <app> -- <command>` runs a command on this computer with that app's values and settings set:
- It starts each development part its app needs that is not running and holds it for the life of its command
- It shares the parts an `up` of its backend runs, and where no `up` runs its parts end with the command
- `zirbana exec portfolio -- pnpm test` works alone, paying part start-up once per command where no `up` runs
- Secret its environment lacks is refused by its variable before any part starts
- It runs its command in the engine's process group, so a terminal's `INT` reaches both, and it passes `TERM` on to the command
- `INT` a terminal did not send reaches the command through `exec`, as `TERM` does
- It waits on the command before it releases its hold
- It exits with its command's status, 128 and the signal's number for a command a signal ends, and the engine's own where no command started
- It ends when its command ends, as `ssh` and a shell do, whatever a background descendant of the command still holds
- Engine sets no `port` for that process, since a process states its own port
- On a machine `exec` waits on its `ssh` session, and on an instance or a container on the act that runs the command there

`exec` holds its process's output:
- Standard output and error each go to a raw pseudo-terminal of their own, output processing off
- Window size is copied at start and `SIGWINCH` forwarded, and input stays on the terminal
- Each line is written unchanged to `exec`'s own output or error, the program's colors kept
- Each line is exported with ANSI escapes removed as one OTLP log record, with that process's resource attributes and its stream
- Records go through the engine's own OTLP encoder to the Collector `local` publishes on `127.0.0.1`
- Process under `exec` writes to a terminal no Collector reads, so `exec` is the one reader that can export its lines
- One pseudo-terminal for all streams merges them and echoes typed input, where one each keeps them apart
- Both relays end when the command ends, so a background descendant holding a pseudo-terminal keeps no `exec` open
- Each relay reads its pseudo-terminal without blocking, and at the command's end reads what is still queued, so no output the command wrote is lost
- Relays of a caller that stops reading keep reading and drop the output, so the command never blocks and `exec` keeps its status
- Output a caller cannot take for a reason other than a closed reader is reported after the command ends, and `exec` keeps the command's status

### [20.3]-[DEVELOPMENT_PARTS]

Each development part is a container ephemeral to its session over a kept volume, which is Aspire's default:
- Container and volume are `zirbana.<backend>.local.<instance>`, on the network `zirbana.<backend>.local`
- Its container starts `'manual'`, restarts `'never'`, and carries `zirbana.session=<backend>.local` and `zirbana.engine=<version>`
- Its volume carries no session label, so a removal by session keeps it

Reaching a part:
- Host process reaches a part at `127.0.0.1` and its kept loopback port, and reads its `HOST` as `127.0.0.1`, never `localhost`
- Node resolves `localhost` to `::1` first, and the guest of a Mac forwards IPv4 alone
- Container of `local` reaches a part at its network alias and container port
- Port is published on `127.0.0.1` alone, since a port published on every interface opens on the Mac's LAN and a Mac reaches no container address
- Object storage publishes no port: `up` and `exec` start the reverse proxy member's container beside it, publishing the loopback port `ENDPOINT` names

Each part's loopback port is drawn the first time it is published and kept for as long as it is free:
- Store draws it on this computer before the part's first create, by binding `127.0.0.1:0` and releasing it
- Drawn port must also bind at `[::1]` and be one no other instance of the backend's record keeps, or it is drawn again
- Store keeps it in the backend's record beside the part's password before that create, and reads it from there alone
- Volume's label never holds it, since a local volume's labels cannot change after its creation
- Every create passes it as `HostPort`, so each create sends one body under one config hash
- Part created with an empty `HostPort` would hash apart from each later create, so a second command beside a running `up` would recreate it
- Container port the record keeps no port for refuses the part
- Ports drawn in one pass stay bound until the pass ends, and a container port asked twice in one pass is the pass's own
- Fixed port collides across backends, and a port drawn at each start breaks a saved client and a shell with no `.env`
- Docker draws in order from 32768 inside the guest, and draws a port a Mac process holds with no error

Before a create the store checks each kept port no container of the project publishes:
- It binds `127.0.0.1:<port>` with `std`'s bind, and `[::1]:<port>` with `IPV6_V6ONLY` and no `SO_REUSEADDR` through `rustix`
- Computer with no IPv6 loopback holds nothing at `[::1]`
- Recreate takes its running part's port unchecked, since the running part's forward holds its own port and the new container starts beside the old
- Where either bind fails, the engine draws a new port, rewrites the record, and `up` names the replaced port
- Start Docker refuses with status 500 and `Bind for <address>:<port> failed: port is already allocated` names that loopback port
- Engine removes the container that refused start left created, and where every failure of a start is such a port the record keeps, draws again
- Each port so refused is never drawn again in that start, even where its bind then passes, so the draws end
- `up` names each replaced port once, from the port its part held before that start to the one it holds now
- Docker in the guest accepts a published port another process of the Mac holds, and the Mac's own listener then answers it
- `std`'s bind on `127.0.0.1` misses a `[::1]` holder that `localhost` reaches first
- Guest's forwarder leaves one warning in `ha.stderr.log` as the only trace of a held port, and retries no forward

Reaching this computer from a container:
- Engine adds `host.docker.internal` at the default bridge's IPv4 gateway to every container of `local` on Linux
- Docker's `host-gateway` also names the bridge's IPv6 gateway where the bridge has one, and a client trying it first fails against an app bound on IPv4
- On a Mac the guest's file maps `host.docker.internal` to `host.lima.internal` through `hostResolver.hosts`, as Lima's `docker-rootful` template does
- Docker's `host-gateway` inside a Lima guest names the guest itself, so on a Mac the name comes from Lima's resolver
- App run by `exec` that a container reaches binds `0.0.0.0` on Linux, where a loopback bind is reached from no container
- On a Mac a container reaches a listener on `127.0.0.1` as one on `0.0.0.0`

### [20.4]-[SANDBOXES]

- Sandbox is an application container with a lifetime and no environment, made from one part or one image
- It runs on this computer unless `on` names a machine
- Sandbox with `on` returns connection values that `zirbana connect` reaches through an SSH forward it holds while it runs
- Machine's loopback is closed to a caller on another computer, and no part is exposed on a public address

### [20.5]-[SESSION_PROCESS]

One detached engine process per user owns the cleanup of every fixture and ephemeral thing, outside its caller's process tree, since a cleanup owner inside the tree dies with it. Docker's `AutoRemove` and `tend` stand behind it.

Socket and protocol:
- Process listens on `session/<engine version>.sock` of the user's engine folder, keyed by `CARGO_PKG_VERSION`
- Each release speaks its own protocol, so each version has its own process
- It speaks JSON-RPC 2.0 one message per line, typed by `jsonrpsee-types` and framed by `tokio-util`'s `LinesCodec` with a limit of 1 MiB
- Line codec is the form rmcp and the engine's stdio adapter already speak
- Its one method is `hold`, with `{ "label": <text> }`, answered with that label once held; an empty label is refused as invalid params
- It checks no peer credential: its socket sits in the user's own folder, and no handshake gate enters code
- Session label and the counts per label sit in `planner::session`, which the binary's `serve` and `attach` call
- Tests read that logic in `planner` with no library target of `zirbana`, which would bring `drivers` and `tokio` into them

Only the engine connects to the process:
- Declaring package starts `zirbana session attach` as a child and speaks the same JSON lines over its standard input and output
- That child holds the socket connection for the test process, and a killed test process group takes the child with it, closing the connection
- Socket path, the start of the process, and its key are written once, in the engine

Start:
- `attach` starts the process by running its own binary again as `zirbana session serve`, with null standard input and its output a pipe
- `serve` calls `rustix::process::setsid` before anything else, a safe function that needs no `unsafe` code and no unstable feature
- `serve` then raises its soft limit of open files to its hard limit, since it inherits its starter's, 256 on a Mac, and a refused accept ends it
- `serve` appends its report to `logs/session.log` of the engine folder, since a process with null streams reports to a file alone
- Null streams keep a caller's pipe from waiting on the process
- `serve` takes an exclusive lock on `session/<engine version>.lock` through std's `File::try_lock`, which takes `flock` with no crate
- It then reaches Docker at the engine's endpoint, removes a stale socket file, binds, and writes one JSON-RPC line to its pipe
- Ryuk pings Docker before it listens, so a socket that binds always serves
- That line is `listening` once it binds, or the error that stopped it, a lock another `serve` holds among them
- `attach` holds `session/<engine version>.sock.lock` shared through std's `File::lock_shared` from its connect until its hold's answer
- Socket absent or refusing, `attach` takes that lock exclusive, connects again, and else starts `serve`, reading its one line within 5 seconds
- Connection closed before its answer fails `attach`, `up`, and `exec`, since no `serve` exits while a caller holds the socket's lock
- Idle, `serve` waits on that lock exclusive through `File::lock`, and exits once it holds it while still idle
- So no `serve` exits while a caller is between its connect and its answer, and a refused wait asks no second try
- Connection the kernel queued and `serve` never accepted would close unanswered at an exit, and macOS shuts down no listening socket
- `serve` removes its socket file before it exits idle, since a killed process leaves its file and dropping a listener unlinks nothing
- Test processes of one run start at once, the socket's lock lets one of them start `serve`, and the process lock keeps one `serve` per version

Session labels:
- Fixture's label is the SHA-256 in hex of `<pid>:<start>:<pgid>` in decimal
- `<pid>` is the test runner's process id, the runner being the parent of the process that starts `attach`, read with `sysinfo`
- `<start>` is the runner's start time in seconds since the epoch, which keeps a reused process id from joining an old session
- `<pgid>` is the process group of `attach`, read by `rustix::process::getpgrp`
- Parent joins the test processes of one run, and separates each run of a runner with workers
- Group separates each run a shell under job control starts
- `up` and `exec` hold `<backend>.local`, so an `exec` joins the parts an `up` of its backend holds
- No `exec` can derive a hash of `up`'s own process, and a hash per process would end an `exec`'s parts with the `up` beside it

Waits:
- Process removes a label's objects 10 seconds after that label's last connection closes
- It exits 60 seconds after it holds no label and runs no removal, counted from its start where it never held one, once it holds its socket's lock
- Both waits are Ryuk's, and a test runner that restarts a worker between files keeps its server
- `serve` takes them as its hidden `--due` and `--idle`, `10s` and `1m` by default, which a test of the process sets to `0s`
- `attach` reads its input under a 1 MiB line limit, answering a longer line `-32007` and a line that is no UTF-8 `-32700`
- Label falls due once: `serve` starts a removal for each label `Counts::due` lists, and the label stays listed as removing until it ends
- `due` lists a label again only after a later close, as Ryuk prunes once, and a removal can run past one wait of `serve`
- Hold of a label whose removal runs raises its count at once and is answered only when that removal ends
- Connection sends its close only after each of its holds was answered, so no close passes its own hold
- `attach` creates objects only after its answer, so no object made under the new hold is listed by the old removal
- Ryuk instead closes a connection reaching it once its prune starts with no `ACK`, and leaves the next try to its client
- Ryuk's prune filters objects by creation time, where `serve` answers a hold during a removal once it ends
- `serve` and `attach` share one folder, so a lock orders an exit after every connect where Ryuk, reached over TCP, needs its client's retry
- Waits run on the monotonic clock: `Counts` takes `std::time::Instant`, and `serve` sleeps until `tokio::time::Instant::from_std` of it
- That clock is `CLOCK_UPTIME_RAW` on a Mac and `CLOCK_MONOTONIC` on Linux, and both stop while the computer sleeps, so neither wait counts time asleep
- Wall clock that steps would end or stretch the waits, and jiff's `Timestamp::now` reads `SystemTime`, which is not monotonic
- `Counts::next` gives the earliest instant a label falls due or the process falls idle, or none while every label is held or removing
- `serve` waits on the listener, each connection, each removal's end, and a sleep until that instant, reading it again after every event
- One instant derived from the counts replaces a poll and a timer per label, as Ryuk resets its one ticker at each change of its count

Removal:
- Process creates nothing and removes by its session label and its engine's version label
- Containers go by force with their anonymous volumes, then networks, then volumes, each object tried whatever another answered
- Each object is removed once, a container whose removal Docker already runs is awaited until removed and removed again, and `tend` takes what is left
- Network or volume a container still held is free once that container's removal ends, so no removal is tried again
- `attach`, `up`, and `exec` create each object with `zirbana.session` and `zirbana.engine`, after they hold their connection
- Caller that holds its connection before it creates leaves no object outside a count
- Version label keeps one engine's session process from removing what another engine's holds under one session label

## [21]-[TESTS_AND_FIXTURES]

Fixture is a part value started for one block of test code, by the engine, in every language a test is written in. The engine does the work a container library does once for every language, so no second container library enters a project.

### [21.1]-[FIXTURES]

- Every fixture is the part value an app declares, started from its member's catalog image with that member's extensions and settings
- Tested servers equal deployed ones, a fixture server's durability settings aside
- Fixtures are ephemeral: the engine starts one at its line and removes it at the end of the block that binds it, and no state unit knows it
- Test in any language takes a fixture by key as `fixtures.<key>` of its app's file, the declared part value with its `structure` folder from the definition root
- Tests start a fixture without running the definition, and a bare part value (`fixture(postgres())`) needs no definition either
- Tests never reach a development or deployed instance
- `fixture` and the engine that starts it arrive with `zirbana` as a development dependency of each language, the crate `zirbana` for Rust
- `instance: 'shared'`, the default, takes a share on a server the run shares, and `instance: 'own'` gives a container per fixture
- Fixture credentials are generated, returned, and never kept
- Fixture reads its `structure` folder from the nearest recorded definition root above its test process's working folder
- Under no recorded root it reads the folder from its working folder, the one base there, which serves a bare part value
- Test runners start under the root: Node and pytest where a person runs them, Cargo at the package's root, `dotnet test` in `bin` or `artifacts`
- Working folder alone fails `dotnet test` and pytest from the root, since a declaration's `structure` is read from its app's folder
- No client sends a folder, no marker file exists, and no path of a computer enters an app's file, which each image build holds
- Identity requests take no fixture, refused naming their category

Scope:
- Fixture's scope is the block holding its binding: `await using` in TypeScript and C#, `with` in Python, and a Rust binding dropped at its block's end
- Its release runs when that block ends by return, failed assertion, or throw
- Block is one test or part of one, so no fixture spans more than one test
- Work tests share belongs to the engine and lasts the run: the server, and one template per distinct request holding its extensions and structure
- What remains per test is a copy, 15 to 21 ms for a template of 40 tables and 13 MB, or an own server answering 0.8 s after its start
- Module's `await using` releases once the module finishes evaluating, before any test of Vitest, `node:test`, or Bun runs, so module scope holds no fixture
- One process holds one file under Vitest's `forks` pool and `node --test`, and every file under Bun, Deno, and Vitest's `threads` pool, so a process names no scope
- No package holds a runner's fixture, hook, or plugin, and the `fixture` method of `attach` takes no scope

Choice by what a test needs:

| [INDEX] | [TEST_NEEDS]                             | [USES]                                        | [STATED_AS]                          |
| :-----: | :--------------------------------------- | :-------------------------------------------- | :----------------------------------- |
|  [01]   | Logic alone                              | No fixture                                    | Nothing                              |
|  [02]   | SQL with no extension or server behavior | In-process engine (PGlite)                    | Outside this product                 |
|  [03]   | Database on a production-like server     | One server per run, a fresh database per test | `fixture(part)`, the default         |
|  [04]   | Control of a server process              | One container per fixture                     | `fixture(part, { instance: 'own' })` |

Row [04] serves a test that pauses a server or cuts its network, which needs a container no other test shares.

### [21.2]-[VALUES]

Every fixture hands test code its request's values, which a test passes where app code passes what `resources()` returns, in the form its language's types accept where app code takes its record:

| [INDEX] | [LANGUAGE] | [FIXTURE_ANSWERS]                                                                                                          |
| :-----: | :--------- | :------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | TypeScript | `fixture(fixtures.<key>)` answers an object the file's interface accepts by structure, released by `await using`           |
|  [02]   | Python     | `with fixture(fixtures.<key>) as <key>` yields the key's record class `R` of `Fixture[R]`, built by keyword                |
|  [03]   | C#         | `await using var` maps `ZIRBANA_` names to values, which `UseSetting` passes and `Resources.Load(IConfiguration)` reads    |
|  [04]   | Rust       | `fixture(fixtures::<KEY>)` answers a guard that derefs to the `backend` record its pair's `read` built, released at `Drop` |

- One type in every language fails where Python, C#, and Rust check a type by its name, and TypeScript checks a record by its structure
- Protocols over `record: type[R]` yield the app's own class in `ty`, Pyright, and basedpyright
- `Zirbana` compiles against no app's record, and separate xUnit classes give their hosts separate databases through `UseSetting`
- Records of crate `zirbana` are no `backend::Db`, `set_var` is unsafe in edition 2024 and shared by a test binary's threads
- Lookups keep `backend` from `std` alone
- `fixtures::<KEY>` of `backend` is a `Fixture<R>`, the pair of its request's document form and `R::read`, so crate `zirbana` builds the app's own record without naming it
- `read` takes `&dyn Fn(&str) -> Option<String>`, since a constant holds no function pointer to a generic `impl Fn` parameter
- `pub type Fixture<R>` names that pair, since spelled out it trips `clippy::type_complexity`
- TypeScript's record carries `Symbol.asyncDispose` and stays assignable to the file's interface under `exactOptionalPropertyTypes`
- Python's `fixture` is a sync context manager, which a sync test and an async test hold alike
- C#'s `Fixture` takes no `CancellationToken`, since xUnit v3's analyzer xUnit1051 warns at each call leaving one out, and its member's readiness bounds a start
- Rust's client is synchronous over `std::process`, with one session per test process in a `static`, so it outlives each `#[tokio::test]` runtime
- Rust's `Drop` sends `release` and waits for its answer, during a panic's unwinding too
- Values are those a host process receives: `127.0.0.1`, the server's published ports, and the share's own user, database, and password

### [21.3]-[POSTGRESQL]

Every PostgreSQL fixture is by default a fresh database per test, copied from a template, on one server per test run. The server holds one template database per distinct request, carrying the request's extensions, its structure, and the work schema, and each test copies it.

Server:
- Shared server of a run is the container `zirbana.fixture.<label>.<instance>` of the Docker project `fixture.<label>`, beside its PgBouncer
- It is made once under the lock `fixture/<instance>.lock` of the engine's folder, and a second test process finds it by that name
- Lock serves the shared server alone, since an `own` server's project is its process's own
- Server found without each of its containers running is made again whole
- Pooler, server, and network a prior start left are removed before the creates
- Container names come from the planner's names of a part's units, so no suffix is spelled beside the catalog's
- It runs on a bridge network of its project, labelled with the run's session label and the engine's version
- Docker's default bridge resolves no container name, and PgBouncer reaches its server by name
- Its ports are loopback ports drawn and checked at each start as a part's are, and never kept, so only a test process on this computer reaches it
- No store record finds it, since a fixture keeps no record
- `session attach` reaches Docker at the engine's endpoint and starts no guest
- `own` fixture is the same server in the project `fixture.<label>.<attach pid>.<handle>`, removed with its PgBouncer and network at the end of its block
- Fixture servers, shared or own, run with `fsync=off`, `synchronous_commit=off`, and `full_page_writes=off`
- Those settings change durability and no SQL behavior, and a fixture outlives no test
- It runs on its container's anonymous volume and on no tmpfs, since tmpfs spends the guest's memory
- It keeps PostgreSQL 19.0's own memory settings, and its `max_connections` takes the whole `MemTotal` of its Docker endpoint as budget

Template:
- Templates are named `t_<16 hex digits>`, the first digits of a SHA-256 over the request's RFC 8785 bytes and each file of its structure folder
- Files enter the hash by name and bytes in name order, each piece prefixed by its length
- Servers outlive their run by 10 seconds, and a document form holds a structure folder's path and not its content
- Names from the request alone then serve old structure to a later run
- Template holds the request's extensions and its structure, applied as to a fresh database, so each copy holds the declared tables at once
- Structure is the `.sql` files of the folder run directly, in byte order of their names, in one transaction as its migrator
- Template database of a share holds its work schema, and a copy carries its queues, messages, key index, and grants
- Template is marked `IS_TEMPLATE true ALLOW_CONNECTIONS false`, since a session on a template fails a copy after about 5 seconds
- Templates found unmarked, left by an interrupted start, are dropped and made again

Copy per scope:
- Each copy's number comes from the sequence `fixtures` of database `postgres`, and the copy is `<template>_<n>`
- Role `<template>_<n>` of the copy logs in with a fresh password and is a member of the template's role
- Each copy is `CREATE DATABASE "<template>_<n>" OWNER "<template>_<n>" TEMPLATE "<template>" STRATEGY WAL_LOG`
- Database grants are made per copy, every right revoked from `PUBLIC`, since a copy takes no grant of its template database
- `FILE_COPY` is slower than `WAL_LOG` in every timed case
- At its scope's end the copy is dropped `WITH (FORCE)`, then its role

### [21.4]-[OTHER_PARTS]

- Within one test, a fixture of a PostgreSQL share is one copy of that share's template database holding its work schema
- Queue fixture of the same app in the same test names that copy
- Stream fixtures are one copy of the stream's database holding its work schema, dropped at the end of their scope
- Shared fixtures of a cache or a bucket give each test a fresh share on the run's server: a prefix and its user, or a bucket and its identity
- Such a share is spelled `<spelling>_<n>` and dropped at the end of its scope
- `instance: 'own'` gives a cache or a bucket a container per test
- Bucket fixtures start the reverse proxy member's container beside their server, publishing the loopback port `ENDPOINT` names, and the server publishes none

### [21.5]-[ATTACH]

`zirbana session attach` holds the session label of its caller's test runner and answers its caller over standard input and output in JSON-RPC 2.0, one message per line, its first line answering its hold:

| [INDEX] | [METHOD]  | [PARAMS]                                             | [ANSWER]                                                   |
| :-----: | :-------- | :--------------------------------------------------- | :--------------------------------------------------------- |
|  [01]   | `fixture` | `{ "request": <document form>, "instance": <word> }` | `{ "handle": <n>, "values": { "<PROPERTY>": "<value>" } }` |
|  [02]   | `release` | `{ "handle": <n> }`                                  | `null`, at the end of the fixture's scope                  |

- `fixture` starts the fixture's containers, and each language's package turns `values` into its form
- `attach` inherits its caller's working folder and walks upward from it once, at its first request stating `structure`, reading each ancestor's entry by its path
- `attach` holds the label, reaches Docker, and answers its caller, while `serve` counts connections and removes a label's objects alone
- Params that fail to decode are answered `-32602` with the path of the refusal from the params, as `request.postgres.bogus`
- Session process that closes the held connection ends `attach` with an error, as it ends `up`
- Killed test processes leave nothing: the session process, outside the test's process tree, removes a run's fixtures after its last connection

## [22]-[STORE_AND_SECRETS]

Stored state holds what no live system can answer, under one owner, one lock per unit, and one root key, and the secret store holds what a person or a vendor issued.

### [22.1]-[STORE]

One store holds everything stored, in a form decided by what a backend holds:

| [INDEX] | [BACKEND]        | [FORM]                                                      | [ENCRYPTION]                        |
| :-----: | :--------------- | :---------------------------------------------------------- | :---------------------------------- |
|  [01]   | `local` alone    | Files under the user's home, in the engine's folder         | None, each file at mode 0600        |
|  [02]   | Holding machines | One bucket, `<backend>-state`, at the backend's object form | Every object but locks, by root key |

- File form serves `local` alone, since a CI run that applies on merge holds no file from a person's home
- Bucket form sits at the object storage form of the backend's `forms`, which a backend with machines states with its first machine
- Environments with machines in a backend whose `forms` holds no object storage form are refused at check, naming their `machines`
- State bucket's form is derived and recorded at the first apply, and a later change of it is a move the plan shows
- Engine makes the state bucket at the first apply outside every unit, since no unit can create the store its own record sits in
- Both forms keep one record of what they hold, and share no interface, since their mechanisms differ

Store holds each thing a live system must never answer:

| [INDEX] | [STORED]                           | [WHY_STORED]                                                   |
| :-----: | :--------------------------------- | :------------------------------------------------------------- |
|  [01]   | OpenTofu state of each unit        | No vendor API says which resources a backend owns              |
|  [02]   | Generated credentials of each unit | No live system ever hands one out                              |
|  [03]   | History of each unit               | Retired marks, held majors, and which commit each unit applied |
|  [04]   | Lock of each unit                  | Concurrent runs on one unit must be refused                    |
|  [05]   | Certificate of each route's name   | One order per name serves every proxy                          |
|  [06]   | Host key of each machine           | Presented keys are compared with a kept one                    |

- Docker objects, daemons, shares inside a server, and cluster objects are read from the systems that hold them and never stored
- Rented machines have the public half of their host key kept in the machine's record from their first boot
- Owned machines have their host key learned at their first `apply` and kept, and a changed key is refused by name
- Host keys are compared by key data, since `ssh_key::PublicKey` equality takes a `.pub` file's comment

Units each own their state, generated credentials, and lock:

| [INDEX] | [UNIT]               | [HOLDS]                         |
| :-----: | :------------------- | :------------------------------ |
|  [01]   | `account`            | Resources of the backend itself |
|  [02]   | `machine/<machine>`  | One machine                     |
|  [03]   | `environment/<name>` | One environment                 |
|  [04]   | `app/<app>`          | One app                         |

- Later units read an earlier unit's generated credentials with a plain read, and only its owner writes them
- OpenTofu persists each unit's state through a remote backend during its run, under the engine's lock, and `tofu` takes no lock
- OpenTofu writes that state at most every 20 s during a run, at once on a graceful interrupt, and at the run's end
- Runner dying between a vendor resource's create and the next such write leaves that resource at its vendor outside state
- Next run then creates it again or meets its vendor's refusal of the name, and one interrupt leaves an interrupted create `tainted`
- Engine keeps each unit's state lineage and serial, and a failed state write leaves an unfinished reconciliation
- OpenTofu's state encryption is on, with a key provider fed by the root key

### [22.2]-[FILE_FORM]

File form keeps one JSON record per backend, `store/<backend>.json` in the engine's folder:
- Record holds each instance's generated secrets by word, its loopback ports, and each share's credentials by name
- Each share's credentials sit under its kind: `login` holds a password, `migrated` a password and a migrator's, `key` an id and a secret
- Each instance's ports map a container port to the loopback port it answers on, kept across commands
- Kept ports another program took are replaced by a new draw, which the command reports
- Commands hold `File::lock` on `store/<backend>.lock` on a blocking task while they write, and a second command wakes at its release
- Without that lock a last writer would drop a password another command's part was created with
- Writes go to a temporary file beside the record at mode 0600, synced and renamed over it, and the folder is synced after
- Record is not encrypted, since a key file under the same home guards nothing a reader of that home lacks
- Records holding a field this engine does not read are refused naming the file, since a writer keeping an unknown field would drop it

### [22.3]-[BUCKET_FORM]

Bucket form keeps each unit's objects apart, so runs holding locks of separate units never write one object:

| [INDEX] | [OBJECT]                                          | [HOLDS]                                     |
| :-----: | :------------------------------------------------ | :------------------------------------------ |
|  [01]   | `<backend>/<unit>/state.age`                      | Unit's OpenTofu state                       |
|  [02]   | `<backend>/<unit>/credentials.age`                | Unit's generated credentials                |
|  [03]   | `<backend>/<unit>/lock`                           | Unit's lock, as plain JSON                  |
|  [04]   | `<backend>/history/<unit>/<YYYYMMDDTHHMMSSZ>.age` | One history record of the unit, by UTC time |
|  [05]   | `<backend>/check`                                 | Probe of conditional writes, deleted after  |

- Every `.age` object is sealed by age to the root key, `ZIRBANA_ROOT_KEY` in the secret store
- `local` holds no root key and no key file
- State bucket's own credential sits outside the secret store, since the self-hosted secret store's records sit in that bucket
- Under R2 that credential is a Cloudflare API token reaching exactly one account, and a token reaching more is refused naming the count
- Engine verifies the token and signs S3 calls with its id as key id and the SHA-256 hex of the token as secret
- Its endpoint is `https://<account>.r2.cloudflarestorage.com`, path-style, region `auto`
- Each call to the bucket or to Cloudflare's API fails, naming the call, once its answer's head or a frame of its body takes over 30 s

Planning probes the state bucket's conditional write before any lock rests on it:
- Probe is a `PUT` of `<backend>/check` under `If-None-Match: *`, then a `DELETE` of it
- Buckets answering with neither 200 nor 412 are refused at planning by name: 501 as holding no lock, any other answer by its status and body
- R2 gave one writer 200 and the other 412 in every race of 2, and 412 to a third write on a held lock
- B2 answers 501 `NotImplemented` to every conditional write, so B2 holds no store and no app's bucket
- `backup` buckets take no lock, and stay any vendor's, B2 among them
- Each `backup` bucket is a resource the backend's unit creates at apply

### [22.4]-[LOCKS]

Each unit has one lock, taken in the bucket form by a `PUT` under `If-None-Match: *`:
- Lock object holds its holder's user, host, engine version, command, and start time as JSON, with no expiry
- Expiring locks free themselves under a long apply, so no lock expires
- Holders release a lock by a `DELETE` under `If-Match` of the `ETag` its write returned, which SeaweedFS and R2 refuse with 412 once stale
- Runs whose lock was removed and claimed again leave the next holder's in place and exit 75, naming the unit
- Runs meeting another's lock are refused naming its holder and `zirbana unlock <unit>`, exiting 75
- Locks released between a refused write and its read are claimed again
- `zirbana unlock <unit>` removes a crashed run's lock and prints the holder it removed, or `lock <unit>: absent` where none is held
- Locks whose holder this engine cannot read are removed all the same, the read's failure printed in place of the holder
- `<unit>` is `account`, `machine/<name>`, `environment/<name>`, or `app/<name>`, the form a lock's object path takes
- Backend whose stored state sits in files holds no lock of a unit, so `unlock` of it exits 64, and an unset `CLOUDFLARE_API_TOKEN` exits 78
- Locks a CI run holds that the code host reports finished are taken over, and the takeover is recorded

One lock per unit guards no reconciliation spanning units:
- One run could apply account generation A and release, a second apply B, and the first then apply an app on A's outputs
- Reconciliations take the `account` unit's lock first and hold it across every dependent unit they apply
- Each reconciliation publishes one release outcome per environment
- Interrupted reconciliations record their unfinished generation, which a later reconciliation resumes before advancing it
- `tend`'s certificate renewal takes its environment unit's lock alone

### [22.5]-[GENERATED_SECRETS]

Each generated secret is named once, by a word of `Generated` in `types`, and drawn from the operating system's random source:

| [INDEX] | [WORD]               | [FORM]                                                                           |
| :-----: | :------------------- | :------------------------------------------------------------------------------- |
|  [01]   | `password`           | 32 letters and digits                                                            |
|  [02]   | `access-key-id`      | 32 letters and digits, and 32 uppercase letters and digits for SeaweedFS's admin |
|  [03]   | `secret-access-key`  | 32 letters and digits                                                            |
|  [04]   | `key-encryption-key` | 32 bytes written as 64 hex digits                                                |

- 32 letters and digits need no encoding in a URL
- SeaweedFS takes its key-encryption key as 64 hex digits alone
- SeaweedFS names its admin identity `admin-` and the key id's first 8 characters, so an uppercase key id meets no lowercase bucket user
- Each member's data states which words its containers read, and the store draws and keeps each by that word
- Secret words no member reads are refused where a record is read
- Share credentials take 32 letters and digits: a login's by its spelling, a migrated database's also `<spelling>_owner`, a bucket key's 2 key words
- `local` keeps every generated password and key in the file form, since a part's volume holds the password `initdb` wrote
- Fixtures' credentials are generated, returned, and never kept

Each wanted instance is checked against its record before anything is drawn:
- Instances whose record lacks a secret their member reads while their volume exists are refused, naming each instance and its volume
- No secret is drawn for a refused instance, since its volume's data may be written under the lacked secret
- Instances with no volume take each lacked secret drawn and keep each held one

Kept secrets are held as `secrecy`'s types and read through `expose_secret` where they are sent:
- `Debug` of a secret, a container's variables, an uploaded file's bytes, or a record prints nothing of it

### [22.6]-[SECRET_STORE]

Secret store holds what a person or a vendor issued:
- Each app's `secret()` values, as `ZIRBANA_<SETTING>`
- Each vendor's credential, under the variable names its provider reads
- `DOCKER_AUTH_CONFIG`, where a planned pull is signed by a host no vendor's credential serves
- `DOCKER_AUTH_CONFIG` is wanted by the plan's registry read alone, which refuses a signed pull where neither the variable nor its host's entry is held
- Under `local` it comes from the invoking environment as Docker reads it, and under a named environment from its secret store
- Root key `ZIRBANA_ROOT_KEY`, wherever a backend has machines
- Each owned machine's key, `ZIRBANA_MACHINE_<NAME>_KEY` with its name in upper snake case
- K3s's server token under `'cluster'`, and the GitHub App's key
- `secret()` whose variable is the root key's or an owned machine's key's fails at check, naming both
- Under `local`, secret values come from the invoking environment's `ZIRBANA_<SETTING>`

Secret store takes one of these forms:

| [INDEX] | [FORM]      | [STATED]                       | [HOLDS]                                                   |
| :-----: | :---------- | :----------------------------- | :-------------------------------------------------------- |
|  [01]   | Self-hosted | Default                        | State bucket's records, sealed by age to each recipient   |
|  [02]   | Doppler     | `doppler.project()` in `forms` | Project named for its backend, one config per environment |

Self-hosted form seals each record by age to each operator's key and to CI's own key:
- Engine makes each operator's age key at that person's first command and keeps it in the operating system's keychain
- Each operator's recipient enters the store's record by a merged change
- CI's own age key is an Actions secret the first apply writes
- Release 1.3.2 of age decrypts from a key file alone and refuses a key `ssh-agent` holds with "unknown identity type"
- Keys in 1Password, the Secure Enclave, or a security key can never decrypt, so each operator holds a key file
- Bare definitions with machines need no secret vendor
- Operators are the repository's owners and collaborators, or an organization's members, recorded and changed by a plan line
- `access` of an environment narrows its operators by `grant(team, role)`

Under `doppler.project()`, each named plan reads its environment's config with `DOPPLER_TOKEN` alone:
- Plan refuses as `Unresolved` each wanted secret the config lacks, naming the secret and its first reader in document order
- Every answer also holds `DOPPLER_CONFIG`, `DOPPLER_ENVIRONMENT`, and `DOPPLER_PROJECT`, which the check reads past
- Wanted secrets are each app's `secret()` where it has a process, each owned machine's key, the root key, and each vendor's credential
- Each wanted kind is one a later step reads (root key, machine key, vendor set), so a plan refuses what `apply` would lack
- Empty values count as held
- `exec` refuses a secret its environment lacks by its variable before any part starts
- CI holds one Doppler service token per environment's config, made by `doppler_service_token`
- Repository unit writes each as repository secret `DOPPLER_TOKEN_<ENVIRONMENT>` by `github_actions_secret`, and each job passes it as `DOPPLER_TOKEN`
- Stored tokens serve every Doppler plan, where Doppler's OIDC login needs a service account of its Team plan
- GitHub Free holds no environment secret in a private repository, and GitHub's provider seals each value itself

Each answer of a secret read maps to one exit status:

| [INDEX] | [ANSWER]                              | [EXIT] |
| :-----: | :------------------------------------ | :----: |
|  [01]   | Wanted secret missing                 |   65   |
|  [02]   | Config Doppler lacks, with its reason |   65   |
|  [03]   | `DOPPLER_TOKEN` unset, naming it      |   78   |
|  [04]   | Token refused                         |   77   |
|  [05]   | Any other refusal or failed call      |   69   |
|  [06]   | Answer holding no object of text      |   76   |
|  [07]   | `DOCKER_AUTH_CONFIG` of another form  |   65   |

Each vendor's credential is held under the variable names its provider reads, with no second name to keep:

| [INDEX] | [VENDOR]     | [SETS]                                                                                   |
| :-----: | :----------- | :--------------------------------------------------------------------------------------- |
|  [01]   | Cloudflare   | `CLOUDFLARE_API_TOKEN`                                                                   |
|  [02]   | DigitalOcean | `DIGITALOCEAN_TOKEN`, or `DIGITALOCEAN_ACCESS_TOKEN`                                     |
|  [03]   | Backblaze    | `B2_APPLICATION_KEY_ID` with `B2_APPLICATION_KEY`                                        |
|  [04]   | Tailscale    | `TAILSCALE_API_KEY`, or `TAILSCALE_OAUTH_CLIENT_ID` with `TAILSCALE_OAUTH_CLIENT_SECRET` |
|  [05]   | Doppler      | `DOPPLER_TOKEN`                                                                          |

- Each vendor's sets sit in its `providers` file, read at each provider's release, and the engine passes whichever complete set it finds
- Cloudflare's credential is its API token alone, since an R2 key derives from a token and the account is read from the one a token reaches
- CI's join of the tailnet takes Tailscale's workload identity federation, with no stored Tailscale secret
- Engine makes one GitHub App through GitHub's manifest flow at the first apply, installed on the definition's repository
- That App holds the repository's settings, contents, Actions secrets and variables, and issues, and the relay makes installation tokens from it
- Every credential but CI's own is read from the secret store by name
- `DOCKER_AUTH_CONFIG` holds Docker's own form, an `auths` entry per host with `auth` the base64 of user and token, refused with any other field
- `auths` can be left out, and a host keyed more than once is refused
- Its entries are keyed as Docker keys them: Docker Hub's as `https://index.docker.io/v1/` alone, every other registry by host name
- Key `docker.io` is refused naming `https://index.docker.io/v1/`, and a key holding a scheme, a path, or no registry host is refused as written
- Each refused entry of one value is named together by its key, with its reason: a key, or an `auth` that is no base64, no UTF-8, or no user and token
- Value that does not decode fails only a plan holding a signed pull, since a person's own Docker value can hold fields the engine reads none of
- That failure names each such reference, its host, and the path and kind of the decode's failure, and a plan signing nothing runs
- GHCR's entry holds a classic personal access token with `read:packages`, since GHCR takes no other token outside a workflow
- Workflow's `GITHUB_TOKEN` signs no pull, since it expires with its job and a cluster pulls after it
- `registry.digitalocean.com` takes `DIGITALOCEAN_TOKEN` as user and password, and an ECR host a 12-hour token `GetAuthorizationToken` issues from AWS's credential
- Entry for a host a vendor's credential serves is refused, naming both

## [23]-[BUILDS]

How an app's source becomes an image: its base, the build input, an app's paths, the generated Dockerfile, the build call, the rebuild rule, and how an image reaches a machine.

### [23.1]-[BASES]

Every app's source is its project folder on a named base, never a build output. The engine builds that folder into an image inside a container, from a multi-stage Dockerfile it generates in memory per base, and no consumer writes a build file, an ignore file for builds, or a Dockerfile.

Source values:

| [INDEX] | [SOURCE]                | [NAMES]                            | [WORKSPACE_ROOT]         | [DEFAULT_BUILD]                       |
| :-----: | :---------------------- | :--------------------------------- | :----------------------- | :------------------------------------ |
|  [01]   | `node(folder)`          | Package folder of a pnpm workspace | Nearest `pnpm-lock.yaml` | `pnpm --filter ./<app> run build`     |
|  [02]   | `python(folder)`        | Project folder of a uv workspace   | Nearest `uv.lock`        | None                                  |
|  [03]   | `dotnet(project)`       | .NET project file                  | Nearest `global.json`    | `dotnet publish --self-contained`     |
|  [04]   | `rust(folder, { bin })` | Crate folder and its binary        | Nearest `Cargo.lock`     | `cargo build --release --locked`      |
|  [05]   | `files(folder)`         | Folder that needs no build         | None                     | None, copied onto the file server     |
|  [06]   | `files(folder, base)`   | Output folder of a base's build    | That base's              | That base's, its output folder served |
|  [07]   | `image(reference)`      | Image pinned by a `sha256:` digest | None                     | None, built by a consumer's own means |

How each base installs, packages, and runs, by its package manager's published recipe:

| [INDEX] | [BASE]   | [INSTALL]                                                | [PACKAGE]                                 | [RUN_IMAGE]         |
| :-----: | :------- | :------------------------------------------------------- | :---------------------------------------- | :------------------ |
|  [01]   | `node`   | `pnpm fetch`, `pnpm install --offline --frozen-lockfile` | `pnpm --filter ./<app> --prod deploy`     | Node slim, as built |
|  [02]   | `python` | `uv sync --frozen --no-install-local`                    | `uv sync --locked --no-editable --no-dev` | Debian slim         |
|  [03]   | `dotnet` | `dotnet restore -a $TARGETARCH`                          | Self-contained publish output             | .NET `runtime-deps` |
|  [04]   | `rust`   | None, Cargo fetches in its build                         | Cargo's binary in `/usr/local/bin`        | Debian slim         |

- Node apps at their workspace root package by `pnpm prune --prod` in place of `pnpm deploy`
- Python images take uv's managed Python and the app's virtual environment from the build stage, its `bin` first on `PATH`
- Virtual project, one no `[build-system]` builds, joins its closure's sources, since uv installs none of its source
- Its folder is copied whole to `/app`, its run image's working folder, and each of its processes states its `entry`
- .NET restores and publishes on `$BUILDPLATFORM` for `$TARGETARCH`, since its output is portable

Toolchains come from each ecosystem's own files, else the newest image a base pins:

| [INDEX] | [BASE]   | [READ_FROM]                                         | [REFUSED_WHERE]                                |
| :-----: | :------- | :-------------------------------------------------- | :--------------------------------------------- |
|  [01]   | `node`   | Root's pnpm pin and lockfile, manifests' `engines`  | No pinned Node meets the range, or no pnpm pin |
|  [02]   | `python` | `.python-version` and `requires-python`, through uv | No managed Python uv finds satisfies them      |
|  [03]   | `dotnet` | SDK `version` and `rollForward` of `global.json`    | No pinned SDK satisfies the version and roll   |
|  [04]   | `rust`   | `rust-toolchain.toml`, through rustup in the image  | No such toolchain is installed by rustup       |

- Node takes the newest pinned image `engines.node` admits
- Build stage unpacks pnpm's release tarball for its platform, of the release pnpm itself switches to for the workspace
- No pnpm of the product's own stands in
- Node 26 images hold no Corepack, and `npm install --global pnpm` once crashed with exit 139 in `node:26.13.1-slim`
- That pin is the workspace root's `devEngines.packageManager`, its `pnpm` entry where it lists more than one, else `packageManager`
- Where both are stated `devEngines.packageManager` governs and `packageManager` is not read, as pnpm reads them
- Entry pnpm ignores, by `onFail: 'ignore'` or by its place in a list, is no pin
- Exact version is installed as written, with corepack's `+<algorithm>.<hash>` build dropped
- Range takes the version the lockfile's first document records under `packageManagerDependencies`, where it satisfies the range
- Range no recorded version satisfies is refused, since only the registry resolves it and pnpm resolves it to the registry's `latest`
- Root pinning no pnpm version, or a package manager other than pnpm, is refused at that field
- Member's manifest names no pnpm, since pnpm reads the workspace root's alone
- Base images are typed constants of each base's module, pinned by digest as catalog members are
- `files` serves through a pinned `static-web-server` image, at `/public`
- `rust` is a base beside `node`, `python`, and `dotnet`

What the product knows of a build:
- Product knows bases and nothing else of a consumer's build: it detects no workspace tool, reads no file of one, and asks none for its inputs
- No build tool, tool manager, or orchestrator of a consumer is assumed, and each base knows its own ecosystem's package manager
- Nothing is built on the deploying computer's own toolchain
- Node or Python installs made on a Mac hold Mac-only native code and are wrong in a Linux image, since a virtual environment is platform specific
- Which files reach an image is each base's packaging rule: `pnpm deploy` takes a package's `files`, else its ignore files
- Project is installed by uv as its build backend packages it, `dotnet publish` takes its items, and a Rust image takes the binary
- No install setting exists: an install comes from the lockfile
- `image(reference)` is the one escape, and no Dockerfile field exists
- Build caches are cache mounts inside Docker, never a host's caches

Settings of a source value are plain configuration a project states:
- `build` is an argument list run at the workspace root in place of the base's own build, and the engine runs it and never reads it
- `build` runs after the install for Node and Python, after the restore for .NET, and after manifests and source are copied for Rust
- Rust's build keeps cache mounts for Cargo's registry, its Git checkouts, and `target`
- `cache` lists folders kept between builds as cache mounts of that step, for whatever a project's own build writes there
- `env` maps each variable a build reads to a setting value of its app, since a bundler bakes such values into its output
- `app` builder prints, in place of that value, the `settings` key whose value is the same object (`===`, `is`, `ReferenceEquals`)
- Values under no key or under more than one key are printed as passed, and the document refuses them at their path
- Secrets are refused in a build's `env`, by name: what a bundler bakes in is public
- Each `env` variable is an `ARG` of the build stage, its setting's value passed as a build argument
- `env` names meet the variable name rule, an ASCII letter or `_` then ASCII letters, digits, and `_`, so no name splits or ends an `ARG` line
- `SOURCE` and `SOURCE_DATE_EPOCH`, the build arguments the engine sets, are refused as an `env` name as `Duplicate` by the backend and the setting
- That refusal reads the base of `files(folder, base)` too, so a definition never replaces a build's snapshot URL or release epoch
- `folder`, `project`, `bin`, `build`, and `cache` refuse a NUL at decode, since each reaches a quoted word of a build line
- `folder`, `project`, and `cache` refuse an absolute path and a `..` component at decode, so no build reads a path outside the repository

Routes refused as the main way to build:

| [INDEX] | [ROUTE]                          | [PEERS]                         | [REFUSED_BECAUSE]                                           |
| :-----: | :------------------------------- | :------------------------------ | :---------------------------------------------------------- |
|  [01]   | Detection by an outside builder  | Railpack                        | Outside project's detection and images, one root per run    |
|  [02]   | Buildpacks                       | Cloud Native Buildpacks, Paketo | Second toolchain, and Paketo's Node buildpack lists no pnpm |
|  [03]   | Dockerfile a consumer owns       | Kamal, SST, Fly.io              | Build file a consumer writes and keeps                      |
|  [04]   | Host build with layer assembly   | .NET SDK, ko, Jib, Encore       | Sound only where output is portable                         |
|  [05]   | Host install patched per package | SST, Alchemy                    | Hand-kept list of native packages                           |

### [23.2]-[INPUT]

Every build's input is the working tree as Git would commit it: tracked files as they sit on disk, and untracked files that no ignore rule matches. A person builds what they see, an ignored file enters no build, and a laptop and CI agree by construction:
- Nothing is refused for being uncommitted or for its size, and nothing is left out in silence
- `plan` and `apply` state the revision and each uncommitted and untracked file that enters a build, with its size
- That statement reads `HEAD <rev> and 3 changed files`, each file listed

Before a build the engine writes that input as one Git tree object, the snapshot, touching no index, branch, or stash of a user:
- `gix` writes it in process: status, the filter pipeline that cleans a disk file into a blob, and the tree editor, and no `git` program runs
- `git2` is not used, since it runs no external filter and stores a large-file-storage path wrongly
- `ignore` crate is not used for a Git repository, since it drops tracked files that an ignore pattern matches
- Snapshot is `HEAD`'s tree with every change between it and the index whatever the pathspecs, then each index-to-disk change inside them
- That tree equals the one `git add -A -- <pathspec>` writes from a copied index
- Without `core.fileMode` the executable bit follows the index entry, off for a new file, since gix's filter pipeline reads it from the disk
- Without `core.symlinks` a regular file keeps a tracked link's mode, since gix's filter pipeline reads the mode from the disk
- Submodule gitlinks follow their checkout unless their own `ignore` is `all`, as `git add` does whatever `diff.ignoreSubmodules` says
- Unmerged paths outside the pathspecs are refused, since Git writes no tree of an index holding one
- Tree id names the input and is content-addressed, so equal content gives an equal id on any computer
- In a clean CI checkout that id equals the tree of `HEAD`, shallow or not
- Definition folder below a repository's root is snapshotted in that repository, as a monorepo holds its definition
- Its paths are taken under its prefix by `:(top)` pathspecs, so the folder a command runs from changes no snapshot
- In a Jujutsu workspace the snapshot is the tree of its working-copy commit, which keeps that user's own tracking settings
- Nearest folder above the definition holding `.jj` is its Jujutsu workspace, read by `jj log` of `@` and `jj git root`
- Git pathspecs limit the snapshot to the paths builds need: one status pass over root files and workspace manifests, then one over each app's paths
- Files outside every app's paths are never read, hashed, or stored
- Folders that are no Git repository are walked under their ignore files into a repository the engine keeps, and their image holds no revision
- That repository is `snapshots/<digest>` of the engine folder, keyed by the folder's path, its `core.worktree` naming the folder
- Repository with no work tree, or one whose work tree holds no definition folder, is walked the same way, since Git commits nothing of it

Refused inside an app's paths, by name:
- Files under large-file storage, tracked or untracked, since BuildKit's Git source checks out their pointer file
- Submodules holding uncommitted work, since their commit leaves that work out
- Submodules whose remote fetches over a scheme other than `http`, `https`, or `git` with no credential, since a builder fetches each from that remote
- Submodules nested in a submodule, each read the same way, a relative URL taken against its parent's remote
- Submodules whose relative URL resolves to no URL, or whose `.gitmodules` URL holds a NUL before gix parses it, which writes it as `%00`
- Submodules whose remote asks a credential of an anonymous `git ls-remote`, since a builder fetches with none
- Paths a Jujutsu working-copy commit holds as a conflict, which jj stores as folders a builder would check out as files

Submodules build only where their remote answers an anonymous fetch, so the snapshot asks each distinct remote as a builder would and refuses one asking a credential before any build, whatever session the solve opens. Remote `git ls-remote` cannot reach fails the snapshot with Git's own words, and one that answers nothing within 30 seconds fails it naming the command, since the network failing is no fault of the remote. Every refusal and every failed ask of one snapshot is reported together, and a refused snapshot writes no ref and no commit.

Ref and commit of a snapshot:
- Engine writes the ref `refs/zirbana/snapshots/<tree>`, which for a clean tree points at `HEAD`
- For a tree with uncommitted work the ref points at a snapshot commit `zirbana snapshot`, parent `HEAD`, this computer's Git author and time
- Snapshot commits already under that ref with parent `HEAD` are kept, so one tree takes one commit
- `git show` of that ref gives back exactly what was built

Inputs refused:

| [INDEX] | [INPUT]                               | [PEERS]                | [REFUSED_BECAUSE]                                                      |
| :-----: | :------------------------------------ | :--------------------- | :--------------------------------------------------------------------- |
|  [01]   | Tree of `HEAD` alone                  | Kamal                  | It drops the edit a person sees, which its users report as a bug       |
|  [02]   | Tracked files alone                   | Nix                    | New files seem not to exist                                            |
|  [03]   | Refusing a tree with uncommitted work | GoReleaser, werf, pnpm | Pipelines that write files trip it, and werf adds `--dev` to escape it |
|  [04]   | `-dirty` suffix on a revision         | Skaffold, buildx       | Every such state looks alike                                           |
|  [05]   | Hash of an archive                    | None                   | It changes with a file's time, owner, and order                        |

### [23.3]-[PATHS]

Paths of an app are every manifest of its workspace, its ecosystem's root files, and the source of the app and of each workspace package it depends on, its closure. A consumer keeps no list of them:
- Every manifest is among them, since a workspace is valid only with each member's manifest present, and uv checks no lockfile without them
- Root files are the lockfile, the workspace file, toolchain files, and shared configuration, per base below
- Where an app states `build`, the engine cannot know what that command reads, so its paths are the workspace

Root files and closures per base:

| [INDEX] | [BASE]   | [ROOT_FILES]                                                                 | [CLOSURE_FROM]                              |
| :-----: | :------- | :--------------------------------------------------------------------------- | :------------------------------------------ |
|  [01]   | `node`   | `package.json`, `pnpm-lock.yaml`, `pnpm-workspace.yaml`, `.npmrc`, `patches` | `link:` and `file:` entries of the lockfile |
|  [02]   | `python` | `pyproject.toml`, `uv.lock`, `.python-version`, `uv.toml`                    | `uv export --only-emit-local`               |
|  [03]   | `dotnet` | `global.json`, NuGet configuration, `Directory.Build.rsp`, imported MSBuild  | Restore graph of `dotnet msbuild`           |
|  [04]   | `rust`   | `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `.cargo/config.toml`      | Path dependencies, members of `Cargo.lock`  |

- Node's root files include `.pnpmfile.cjs`, `.pnpmfile.mjs`, `tsconfig.json`, and `tsconfig.base.json`
- Rust's root files include `rust-toolchain` and `.cargo/config`, read in the workspace root and every folder above it, as Cargo and rustup read them
- Python's version comes from the nearest `.python-version` or `.python-versions` from the app up to its root, as uv reads it
- .NET's root files are those of each project folder of the closure and every folder above it, and each MSBuild file a project imports
- Closures of pnpm and Cargo are read from the snapshot's manifests and lockfile, where they are stated literally, and no program runs
- `link:` entry names a folder relative to its importer under `importers`, and relative to the workspace root under `snapshots`
- Any other entry is looked up by key in `packages`, its `(peer@version)` suffix dropped, and its `resolution` decides it
- `directory` resolution is a folder relative to the workspace root, and its own entries under `snapshots` are followed
- `tarball` resolution under `file:` is a file relative to the workspace root
- Injected workspace package is such a folder, written `file:<path>`, or `<name>@file:<path>` where an alias renames it
- Injected packages are recorded as `link:` where pnpm dedupes the copy, and the closure follows either form
- Closures of uv and .NET are exact only as their own tool evaluates them, so the engine runs that tool in a container of that base's build image
- `uv workspace list --paths` runs for every member, virtual ones among them, then `uv export --package <app> --only-emit-local`
- .NET runs `dotnet msbuild` with `-target:GenerateRestoreGraphFile` for project references, then `-preprocess` for imported files
- That container holds the snapshot's manifests and root files alone, its reading kept under a hash of its image, command, and files' bytes
- Reading is kept at `readings/<key>` of the engine folder, and a held one is served with no container
- Evaluation runs as a helper container labelled `zirbana.project=helper` with `zirbana.time` of 10 minutes, its upload, run, and wait bounded by them
- Its files go under `repo/` of a tar uploaded at `/`, and its container is removed on every path out of its create
- No tool of an app is needed on the deploying computer or on a CI runner, which hold Docker and Git alone
- One reading per base serves every computer, so a laptop and CI name the same paths
- Cargo members outside the closure take an empty file at each target their manifest infers, so Cargo loads the workspace without their source
- Files a project reads from outside its closure are absent from a default build, which fails inside the builder, and such an app states `build`
- Such files are read through `tsconfig` `paths` alone, `include_str!`, `<Compile Include>`, or a relative path

### [23.4]-[DOCKERFILE]

Generated Dockerfile opens with a `src` stage that adds the snapshot by Git, and every later stage copies from it, so its text is constant across snapshots. The build stage then holds, in order, the build image, the base's prelude, `WORKDIR /repo`, the root files with Node's `file:` tarballs and `file:` folder manifests, Node's `pnpm fetch`, the workspace manifests with Node's `file:` folders, Rust's empty targets, the install, the closure's source, the file the app reads its resources through, an `ARG` per `env` variable, the build under its cache mounts, and the package step. The last stage is the base's run image with the packaged output, or the file server with the served folder of `files(folder, base)`.

- Generated Dockerfiles copy manifests and root files, install, then copy the closure's source, and never copy everything before the install
- `pnpm fetch` reads each `file:` tarball and each `file:` folder's manifest, and fails where one is absent
- Each `file:` folder is copied whole before the install, whether or not an app states `build`, since pnpm copies it into `node_modules` there
- For a default build the closure chooses the `COPY --from=src` lines, so an unrelated change keeps an app's layers
- One manifest line exists per member of the workspace, and one source line per workspace package of the closure
- Where an app states `build`, one line copies the whole `src` stage after the install, and its command stands where the default build does
- File an app reads its resources through is written by a `RUN install` heredoc, since Git ignores it and no snapshot holds it
- Each path a line names is quoted for its shell or written in a `COPY`'s JSON form, so a folder holding a space builds
- That heredoc's delimiter is `ZIRBANA` with underscores, longer than any line of the file that could close it

Form of a generated Dockerfile for `node('./apps/portfolio')`, whose exact text is the engine's:

```dockerfile
FROM scratch AS src
ARG SOURCE
ADD ${SOURCE} /
FROM <node-image>@sha256:<pin> AS build
ARG TARGETARCH
ADD --unpack=true https://github.com/pnpm/pnpm/releases/download/v<version>/pnpm-linux-${TARGETARCH/amd64/x64}.tar.gz /usr/local/lib/pnpm/
RUN ln -s /usr/local/lib/pnpm/pnpm /usr/local/bin/pnpm
WORKDIR /repo/<root>
COPY --from=src ["package.json", "/repo/package.json"]
COPY --from=src ["pnpm-lock.yaml", "/repo/pnpm-lock.yaml"]
COPY --from=src ["pnpm-workspace.yaml", "/repo/pnpm-workspace.yaml"]
RUN --mount=type=cache,target=/store pnpm fetch --store-dir /store
COPY --from=src ["apps/portfolio/package.json", "/repo/apps/portfolio/package.json"]
COPY --from=src ["packages/<package>/package.json", "/repo/packages/<package>/package.json"]
RUN --mount=type=cache,target=/store pnpm install --offline --frozen-lockfile --store-dir /store
COPY --from=src ["apps/portfolio", "/repo/apps/portfolio"]
COPY --from=src ["packages/<package>", "/repo/packages/<package>"]
RUN install -D -m 0644 /dev/stdin /repo/apps/portfolio/<resources-file> <<'ZIRBANA'
<resources>
ZIRBANA
RUN pnpm --filter ./apps/portfolio run --if-present build
RUN --mount=type=cache,target=/store pnpm --filter ./apps/portfolio --prod deploy /out --offline --store-dir /store
FROM <node-image>@sha256:<pin>
WORKDIR /app
COPY --from=build ["/out", "."]
```

### [23.5]-[SOLVE]

Each image build, an app's or a catalog member's, is one `Control.Solve` of BuildKit over gRPC on the building daemon's own socket:
- Solve call runs here and on a machine through `docker system dial-stdio`, h2c with prior knowledge on the transport the Docker driver holds
- Generated Dockerfile goes inline as the frontend input `dockerfile` of `dockerfile.v0`, and the request sends no build context
- Build arguments are `SOURCE`, `SOURCE_DATE_EPOCH`, and each `env` variable, beside the image's labels and its one `platform`
- `moby` exporter writes the image into the daemon's store with `rewrite-timestamp`, `oci-mediatypes`, and `unpack=false`
- `containerimage.digest` of the answer names the built image
- Each solve builds one platform and opens no session, and the driver fails it after 30 minutes with no status of its `Control.Status`
- `SOURCE_DATE_EPOCH` is the committer time of `HEAD`, or of the snapshot commit where no `HEAD` exists
- No helper program runs a build, since one solve serves every build route Docker's `/build` endpoint and `docker buildx` offer

Sessions enter only where a build needs one:
- `type=gha` caches take no session, since BuildKit's `gha` cache reads its token from attributes and never calls the session
- Secrets, registry caches, and pushes to a registry that asks credentials take a `Control.Session` the engine serves on that connection
- That session serves `moby.filesync.v1.Auth`, its id in `SolveRequest.Session`, since registry credentials come from a session's `Auth` alone
- Tunnelled registry asks no credential, so a push to it takes no session

Builder fetches the snapshot with Git, which BuildKit does natively, so what is built is exactly what is named and no file is read again:
- `SOURCE` is `git://<host>:<port>/<digest>?ref=refs/zirbana/snapshots/<tree>&checksum=<commit>`, `<digest>` the SHA-256 of the repository's path in hex
- Named refs with their commit as checksum, never a bare commit, let the builder's kept repository offer what it has
- `&submodules=false` ends the URL where no gitlink lies inside the paths, so such a build fetches no submodule
- Engine serves the repository by `git daemon --inetd --export-all --strict-paths`, one process per connection, since `gix` has no server side
- Its `--interpolated-path` names the repository, so the daemon serves it whatever path a fetch asks
- Its loopback port is drawn from the repository's path between 28,672 and 32,767, so one repository keeps one port across commands
- Each command binds its drawn port alone under `SO_REUSEADDR` and never `SO_REUSEPORT`, so no listeners share a port
- Connection left in `TIME_WAIT` keeps no repository off its own port, since `SO_REUSEADDR` binds past it
- Drawn port that a bind or listen finds held passes to the next port, wrapping at 32,767
- On a Mac `SO_REUSEADDR` binds `127.0.0.1` beside another program's `0.0.0.0` or `[::]` listener, taking its loopback connections
- So a Mac passes to the next port where a bind of `0.0.0.0` under `SO_REUSEADDR` is then refused
- Linux refuses the loopback bind itself beside such a listener
- Second command of one repository at once serves on the next port, since a command's daemon ends with that command
- BuildKit then keeps a second repository for that URL, whose first fetch starts empty
- BuildKit finds its kept repository by the remote URL, port included, so a port drawn per command would force a full fetch at every build
- Machine daemons reach that port through an SSH remote forward of the same port, on the connection that carries the tunnelled registry
- Local daemons reach it on loopback on Linux and at `host.lima.internal` from the engine's guest on a Mac
- Git is on the deploying computer and in a machine's baseline
- Builder's checkout fixes modes from Git and owner root, so equal trees give equal `COPY` keys on any client under any commit id
- BuildKit keys the Git source by commit and `COPY` by content, so a laptop's snapshot commit and CI's commit of one tree share every cache
- Differing commit ids of one tree cost a builder only the fetch
- BuildKit's `COPY` keys ignore modification times, so the engine keeps no second rule for cache hits

Platform:
- Images are built for their machine's architecture, and emulation is never chosen
- Stages with portable output (a Node bundle, .NET) run on the building daemon's own platform
- Stages that produce architecture-specific files run on a daemon of the target's architecture, this computer's where it matches
- Else they run on the target machine's own daemon, over the SSH connection the engine holds, as Kamal's `remote` builder does
- Before a solve the driver pulls each base image the daemon lacks, for its own platform and then the build's, with no credential
- Each base is checked for one exact platform: the platform manifests a containerd store lists available, else a graph store's image `os/architecture`
- Inspect with no platform answers any platform the daemon holds, so a cross build would otherwise pull its base again at every build
- BuildKit with no session resolves no `FROM` image from any registry, ECR Public among them, and refuses it with `no active sessions`
- Generated workflows pick a runner of the machine's architecture

Cache of a build in CI:
- Builds in a GitHub job export and import their cache by the solve's `type=gha` entry, `version=2`, `scope` the app's name, and `mode=max`
- Its `token` and `url_v2` come from `ACTIONS_RUNTIME_TOKEN` and `ACTIONS_RESULTS_URL`, which the job's `github-script` step exports
- Runner daemons whose image store is a graph driver are refused by name from `/info`'s `driver-type`
- Moby registers `gha` under the containerd image store alone
- Under another code host a build exports its cache to a registry with `mode=max`, through a session the engine serves

### [23.6]-[REBUILD]

Rebuilds are decided by a hash over the tree ids of an app's paths, its generated Dockerfile, and the values its `env` names. The hash is SHA-256 of the canonical JSON (RFC 8785) of those inputs, and the Dockerfile holds each base pin, so a changed pin rebuilds:
- That one rule holds with no knowledge of any build tool
- Git hashed every file, so no file is read again
- Image digests decide no rebuild, since identical builds can differ in digest
- For a base's default build an app's paths are its closure, so a change in them rebuilds it and a change outside them rebuilds nothing of it
- Where an app states `build`, any change in the snapshot runs its build, and its `cache` folders keep an unaffected build short
- Releases follow only where the layer digests of the built image differ from those of the one running
- `plan` compares the hash with the `zirbana.build` label of the current image and states for each app which case rebuilds it
- Only `apply` builds, and `up` runs apps through `exec` with no image

Labels of an app image:

| [INDEX] | [LABEL]                             | [HOLDS]                                                                    |
| :-----: | :---------------------------------- | :------------------------------------------------------------------------- |
|  [01]   | `org.opencontainers.image.revision` | Commit of `HEAD`, absent where the input has no revision                   |
|  [02]   | `zirbana.tree`                      | Snapshot's tree id, so uncommitted work shows where it differs from `HEAD` |
|  [03]   | `zirbana.build`                     | Rebuild hash                                                               |

### [23.7]-[TRANSPORT]

Every app image a machine runs is one its own daemon built, or a registry reference by digest:
- Under `'machine'` the registry is tunnelled: a registry on the deploying computer, reached from each machine by an SSH remote forward
- That is Kamal's mechanism, and a tunnelled registry needs no vendor resource
- Tunnelled registry is container `zirbana.registry.distribution` of project `registry`, a pinned `distribution` image, its volume of the same name holding its store
- Its port 5000 is published on the deploying computer's loopback alone, and its start is gated by `{ http: '/v2/' }`
- `planner` builds and plans it as every container, its labels deciding a recreate
- Pushes tag an image `<registry>/<backend>/<app>:<digest>`, push it, remove the tag, and read its manifest back for both digests
- Tag is removed whether or not the push passed, and a failed push and a failed removal are reported together
- Machines pull `127.0.0.1:<port>/<backend>/<app>@<manifest digest>` through their remote forward, over plain HTTP, which Docker allows on loopback
- Docker of a machine whose `/info` `InsecureRegistryCIDRs` lacks `127.0.0.0/8` is refused at planning as untunnelled, naming `insecure-registries`
- Image ids are the manifest digest under Docker's containerd image store and the config digest under a graph driver
- Images a machine's own daemon built are created there by the id `containerimage.digest` and that daemon report
- Solve that built it exports that image to the tunnelled registry through that machine's remote forward, and every other machine pulls it by digest

Under `'cluster'` no registry is stated, since a node has no Docker daemon to load into:
- K3s runs `--embedded-registry`, with a mirror of a name no registry holds
- Engine writes each image as an archive into `agent/images/` of up to 2 nodes
- Every image a kept release names is kept as an archive by digest in the backup bucket
- Engine writes that archive to a node whenever no node holds the image

## [24]-[DELIVERY]

Merged changes are applied, a schedule finds drift, and no person types a deploy command on the delivery path. Delivery holds every GitOps property but pull, with no agent on a machine.

### [24.1]-[RECONCILIATION]

Path from a declaration to reality:
1. Pull requests run `check`, which plans every affected state unit, posts each plan, and fails where the workflow file is stale
2. Merges to the main branch run each environment's release job, which applies its units in dependency order: backend, machines, environments, apps
3. Daily maintenance jobs per environment plan every unit and report drift, and `tend` on each host removes what expired
4. Failed applies stop their unit where they failed and fail their run, and the next plan reads what exists

Reconciliation is push:
- Each person's computer or CI run reaches each machine and applies, and no agent on a machine polls a repository
- Every deploy peer read pushes: Kamal, Coolify, Dokploy, and Uncloud
- Resident pull agents (comin polls Git from each NixOS machine) fit no fixed baseline on a stock distribution
- `tend` runs on each host for what must happen between runs
- Local development, CI, and schedules call the engine with an environment name, and no step is written once per caller
- First applies run from a person's computer, since no CI identity exists before one

Scheduled plans see what a driver reads:
- Labelled Docker objects, marked files and units on a machine, shares inside a running server, cluster objects, and vendor resources in state
- Things made by hand beside those (a package, an unmarked file, an unlabelled container) are unseen
- Changes made by hand to what a driver reads are reported as drift and stay until the next release applies

### [24.2]-[WORKFLOW_FILE]

One generated GitHub Actions file, `.github/workflows/zirbana.yml`, holds a job per environment and per kind of effect. It is in YAML because GitHub accepts no other form, it is generated output no person edits, and it is no workflow builder:

| [INDEX] | [JOB]                    | [TRIGGER]                                              | [DOES]                                               |
| :-----: | :----------------------- | :----------------------------------------------------- | :--------------------------------------------------- |
|  [01]   | `check`                  | Pull request and merge group                           | Plans, tests, and checks the file                    |
|  [02]   | `preview`                | Pull request                                           | Reconciles the pull request's copy                   |
|  [03]   | `release-<environment>`  | Merge after the job before it, or the relay's dispatch | Releases that environment, or resumes a waiting step |
|  [04]   | `maintain-<environment>` | Daily, at the minute of the repository's id            | Drift, tried restores                                |
|  [05]   | `rollback`               | `workflow_dispatch`                                    | `zirbana rollback`                                   |
|  [06]   | Outside probe            | Schedule, where a zone is not at Cloudflare            | Probes every route from `ubuntu-slim`                |

- Release jobs run in the order `environments` lists, each needing the one before
- Release jobs run on their environment's `github.runner()` daemon, which serves that environment alone
- Relay starts a release job at a waiting step's hour by `repository_dispatch` of type `release-<environment>`, which the GitHub App's Contents write sends
- Environments with no runner release on a hosted runner of their machines' architecture
- `maintain-<environment>` always runs on a hosted runner
- Release, preview, and rollback jobs hold `concurrency` with `queue: max`, `rollback` in its environment's group
- `generate` writes the file, and writes it again when an environment or a runner changes
- Plan runs' stale check guards the workflow file, and no file app code reads is committed for a check to compare
- `generate` serializes the file through `serde-saphyr` from `serde` records, each job's steps whole with no anchor or alias
- `serde_yaml_ng` and `serde_yml` fail advisories
- Each `uses:` is `<action>@<commit>` with its tag as a comment, which GitHub's parser reads with no error
- `generate` writes `.github/workflows/actions.lock` from the same pins, so no extension runs and a repository requiring a lockfile accepts it
- Each action's tag, commit, `owner_id`, and `repo_id` sit in `crates/catalog/src/actions.pin`
- Hosted jobs name `ubuntu-26.04`, or `ubuntu-26.04-arm` where every machine is arm64, and never `ubuntu-latest`, which moves
- `ubuntu-24.04` holds Docker 28.0.4, which refuses API 1.53
- Gate reads each workflow file snapshot with `@actions/workflow-parser`

`plan` prints each environment's committed cost and modeled cost apart. Each modeled line names its volume, and each included allowance is subtracted once per account. Prices come from a vendor's price API with the plan's own token where one answers, else from dated prices in that vendor's module, and the plan prints the hourly price of the last tried restore's machine.

### [24.3]-[CI_ACCESS]

CI's credential is a repository secret the repository unit writes by `github_actions_secret`, which GitHub's provider seals itself:

| [INDEX] | [SECRET_STORE]                 | [CI_HOLDS]                                                                        |
| :-----: | :----------------------------- | :-------------------------------------------------------------------------------- |
|  [01]   | `doppler.project()` in `forms` | One Doppler service token per environment's config, `DOPPLER_TOKEN_<ENVIRONMENT>` |
|  [02]   | Self-hosted                    | CI's own age key                                                                  |

- `doppler_service_token` makes each token, its secret named with the environment's name in upper snake case
- Each job passes its environment's token as `DOPPLER_TOKEN`
- Each environment's token is a repository secret, since a private repository on GitHub Free holds no environment secret
- Doppler's OIDC login needs a service account identity, which Doppler's free plan lacks
- Every other credential, the root key and each machine's key among them, is read from the secret store by name

CI jobs that reach a machine join the backend's tailnet first, by Tailscale's workload identity federation through `tailscale/github-action`, which runs `tailscaled` in kernel mode under CI's tag. Each job then reaches a machine over its one SSH connection, as every caller does, under the tailnet policy's Tailscale SSH rule `accept` for CI's tag.

`github.runner()` is a daemon its environment's machine keeps:
- It registers once by a registration token the repository unit reads with GitHub's credential
- It registers as `config.sh --unattended --replace --labels zirbana-<environment>`
- Just-in-time configurations serve one job and need a repository administrator's credential on the machine at every restart
- It is refused in a public repository, which a self-hosted runner should almost never serve

Engine makes one GitHub App through GitHub's manifest flow at the first apply, installed on the definition's repository, its key in the secret store:
- It holds the repository's settings, contents, Actions secrets and variables, and issues
- Relay and outside probe make installation tokens from it

### [24.4]-[RELEASES]

Each release is an immutable manifest per environment, `releases/<environment>/<id>.json`, in the store. It holds revision, tree, document hash, artifacts, member image digests, settings' values and secrets' names, placement, each share's target structure fingerprint, each `once` task, and the manifest it replaces.

Each operation, `operations/<environment>/<id>.json`, is written under the environment unit's lock before its first change, appends each step's receipt, and ends `baking`, `released`, `reverted`, `stopped`, or `superseded`:
- Runs whose revision is an ancestor of the environment's newest released one record `superseded`
- Runs finding an unfinished operation resume it from its last receipt
- Locks held by a CI run the code host reports finished are taken over, and the takeover recorded

First releases of a revision's tree write its artifacts record, each app image's digest and build hash. Every environment after the first applies the artifacts the first environment released for that revision and builds nothing; it is refused only where the first has not cleared every batch's watch for that revision, so later environments release and revert apart.

Operations run in order:
1. Apply structure changes that add, since an old release still reads what a removal drops
2. Run each `once: 'release'` task
3. Replace processes one machine at a time, under `'cluster'` one pod at a time by a rolling update of one surge and none unavailable
4. Watch each batch by every rule selecting its process
5. Bake with the replaced containers kept, the relay starting a rollback where a rule fires
6. Apply the replaced manifest's removing changes after the bake

- Failed watches return their batch and every one before it, and record `reverted`
- Where a release modified, or a task removed, an object the replaced code reads, its operation records `stopped` naming it
- Settings and connection values reach a release as its variables, and a changed value is a new release
- Part instances are no release, as Kamal's accessories are none of a deploy

Replacing one process follows kamal-proxy's order, with the reverse proxy on every machine of the environment:
1. Start the new container beside the old, with no published port
2. Add it to every proxy serving its process
3. Wait for its check to pass on every proxy, or for its container's start where it states no `ready`
4. Remove the old one from every proxy and drain it
5. Stop the old one

- Processes with no port follow that order without the proxy: start, wait, then stop the old one
- Stop-first applies to a process that holds a host port and to a single holder of a volume, which is Uncloud's rule
- `plan` names each process with no `ready`

Each batch is watched by reading `vmalert`'s `/api/v1/alerts` every 10 s for 60 s, failing at a firing alert whose labels name a new `service.instance.id` of the batch. Its bake is the longest `for` of a `current` rule, or `over` of a `count`, `ratio`, or `percentile` rule, selecting the process.
- `service.instance.id` is a promoted label and `service.version` is not, so a new instance names its batch
- `vmalert` is the one evaluator of every environment, and only `current` takes `for`

Each image an environment releases is archived as an OCI layout by `GET /images/{id}/get` on the daemon that built it, streamed part by part through `bollard` into a multipart upload of `rusty-s3` to that environment's backup bucket:
- Rollbacks on a machine holding no image load it by `POST /images/load` and create its container by that id
- Images saved by id and removed load as a dangling image at the same id, which a container is created from
- Releases record each image's platform beside its id, and a machine of another platform takes no image of that release
- Manifests and their archives are kept while among the environment's last 5 `released` or inside the backup horizon
- `tend` keeps the same 5 releases' images on each machine, read from `keep.json`

Tasks (`once: 'release'` or `once: 'seed'` of a process) run as a container `<app>-<task>-<release>`:
- Each takes `ZIRBANA_RELEASE`, `ZIRBANA_ATTEMPT`, and the new release's variables, with no port and a 1 hour timeout
- Its container is kept until its outcome, and its exit status is read from Docker on resume
- It is rerun under a raised attempt only where its machine is gone
- Under `'cluster'` each task is one Job with no retry of its own
- Tasks run at least once, and a seed runs once in each database the engine has just made

### [24.5]-[ROLLBACK]

`zirbana rollback <environment> [--to <release>]` applies a kept manifest of that environment as an operation, the previous `released` one by default:
- It runs from kept images or their archives, building nothing and changing no other environment and no source
- It runs no task and reverses no structure, and is refused where the live structure lacks an object the target's fingerprint held
- It keeps secrets and generated credentials current
- It pins that environment's apps at the target, which each plan prints
- First merges changing a pinned app in that environment release it past the pin
- Workflow's `rollback` job runs it on `workflow_dispatch`

### [24.6]-[PREVIEWS]

`each: 'pull-request'` of an environment makes a copy per open pull request, project `<backend>.preview-<number>`, on that environment's machines:
- It holds its own PostgreSQL and Valkey instances, and its own buckets per request at the environment's object form, removed with it
- It shares the environment's directory, relay, and telemetry, with its own clients and redirects registered by API
- Its names take labels `pr-<number>` under one wildcard certificate
- It holds no backup
- Its mail is captured unless its environment's own `forms` names a delivering form, since it never takes the backend's
- Under capture every copy and the environment's directory submit to one Mailpit of the environment, its store on a volume and its count unbounded
- Relay tags each copy's message with `pr-<number>`, and the copy's removal deletes its messages by that tag
- Directory mail takes no tag, since Zitadel's payload names a user and an organization and no client
- Captured messages yield no outcome event, and under capture no mail from outside reaches a copy
- Under a delivering form the environment registers its own domain, records, key, and webhook once, and no copy registers or removes any
- Relay routes received mail and each outcome to its copy, by the subaddress and by the vendor's id of the send
- Mail to a removed copy's subaddress is counted and dropped
- `plan` prints what the copies share at their vendor and with which environments, from the domains the environment's key reaches
- Under Resend that is the team's 10 requests a second, its quota counting received mail, one suppression list, and the bounce and complaint pause
- Resend team of the environment's own, its key in the environment's config, shares none of them
- Stalwart in `members` gives the copies a server shared with no other environment
- `connect mail` opens Mailpit's web interface at the copy's tag
- `plan` refuses a copy past its machines' memory, printing how many fit
- First pushes make it, the `preview` job reconciles it at each push, and close or `tend` removes it
- It is `expiring('3d', { renew: 'activity' })`
- Its database is its `structure` applied fresh, or its `once: 'release'` then `once: 'seed'` tasks
- Production rows reach no copy until a masking value exists

### [24.7]-[MAINTENANCE]

`maintain-<environment>` applies nothing. It runs the environment's tried restores, and keeps one drift issue per environment, opened at drift, replaced at each run, and closed when clean:
- Each issue shows each drifted machine object and each structure statement
- It shows each `resource_drift` of `tofu plan -json -detailed-exitcode` apart from each `planned_change`
- It shows each recovery age past its limit, and a pin printed as a pin

### [24.8]-[TESTS]

Each source value takes `test`, an argument list defaulting to its base's convention:
- `zirbana ci check` runs it in a container of the app's build stage, with the host's network and the session socket
- It mounts one `roots/` entry naming `/repo` into the container's engine folder beside the socket, since that tree's app files are written from root `/repo`
- It runs for each app whose paths a change touched
- CI builds export their cache to the code host's cache service, `type=gha` version 2 under GitHub
- Elsewhere CI builds export their cache to the account registry with `mode=max`

## [25]-[VERSIONS_AND_MOVES]

### [25.1]-[VERSIONS]

Parts default to newest, and this product performs upgrades of their stored data:
- Newest is the version the catalog of the installed release of this product names, so a part rises when a project raises this product
- Resolving makes no network call
- Minor releases arrive with a release of this product
- Catalog names a prerelease of a part that stores data where one is the newest
- PostgreSQL's default major is 19

Majors:
- Major release of a part that stores data is held until a writer states it as `major` of an instance
- `major` is the one place consumer code names a version, as `instance(postgres, '<name>', { major: 19 })`
- Instance keeps the major it was created with
- When the catalog's major moves past an instance's, a plan stops by name until a writer states `major`
- `major` is a whole number from 1 to 65535, `NonZero<u16>`, since no major is zero
- Major the catalog does not name, its newest or one it keeps an image of, is refused at planning
- Instance holding an older major runs on the catalog's kept image of that major
- Hosted form takes `major` of its instance and serves that major where its vendor serves it
- Major its vendor does not serve is refused as a conflict of fact, naming the majors the vendor serves
- That refusal reads each vendor's list of the majors it serves through its provider at plan time
- Company holding 19 so moves to `neon.postgres()` with its hold kept, since Neon serves 19

Pins:
- Each member pins its image by digest as a typed constant of its member module, which `cargo xtask bump` rewrites
- Pin, a member's or a base's, names the first registry where the project publishes the same `linux/amd64` and `linux/arm64` manifests
- Bump reads both platforms' digests from each registry and refuses a pin where they differ
- Index can differ while its platform manifests match: Traefik's on Docker Hub alone adds riscv64

Registries in the order a pin takes them:

| [INDEX] | [REGISTRY]                | [PINS]                                                               |
| :-----: | :------------------------ | :------------------------------------------------------------------- |
|  [01]   | GitHub Container Registry | RustFS, SeaweedFS, Valkey, `uv`, the file server                     |
|  [02]   | Quay                      | `curl`                                                               |
|  [03]   | ECR Public                | PostgreSQL image's base, and copies of the official images bases use |
|  [04]   | Project's own registry    | MCR for .NET, where the project publishes on no other                |
|  [05]   | Docker Hub                | Only where no other registry holds the same digests                  |

Catalog pulls send no credential, so each counts against the pulling daemon's own address:
- Docker Hub allows 100 per IPv4 address or IPv6 /64 each six hours, a Personal account 200 across every address it signs, and counts no `HEAD`
- ECR Public allows 1 unauthenticated pull a second and 500 GB a month
- GHCR and Quay publish no pull-count window
- Pull by digest of an image a daemon holds counts nothing
- No catalog pin names Docker Hub but the PostgreSQL image's route after GHCR
- `postgres:19` exists outside Docker Hub only on `public.ecr.aws` and `mirror.gcr.io`

### [25.2]-[UPGRADES]

PostgreSQL major changes its data directory's format, so each form of a stateful member states how its stored data is converted, and the engine runs that conversion:
- Major upgrade with no `backup` target is refused
- Major upgrade without a tried restore of the newest full backup or the one before it is refused
- Window can fall between a full backup and its tried restore, so the one before counts
- CloudNativePG calls an in-place upgrade an exceptional operation that carries inherent risks and recommends a full backup first
- Catalog keeps an image of each major it can upgrade from, since a conversion needs the old major's programs and extension files
- Kept images are the one exception to the rule that no code serves an older version
- Each kept image is the member's own, since pgautoupgrade publishes old-major builds with no extension libraries
- NixOS sets its major explicitly and never floats it, which is what held means here

PostgreSQL:
- Server's own `pg_upgrade --swap --jobs --sync-method=fsync` runs in a one-off container, and no outside upgrade image is used
- New major is never started unless `pg_upgrade` exited 0, since one a kill left starts and serves empty tables
- Old folder holding `global/pg_control.old` after a failed run is restored by pgBackRest `--delta` from its backup, and the new major is made again by `initdb` before the rerun
- Old folder without `global/pg_control.old` is intact, and the new major alone is made again
- `pg_upgrade` to 19 keeps optimizer statistics
- `pg_upgrade` to 19 refuses a cluster with btree_gist indexes on `inet` or `cidr`, or with CR or LF in a name
- Procedure refuses such an instance by name before it stops anything
- Full-text, `pg_trgm`, and `fuzzystrmatch` indexes need a reindex after an upgrade to 19, and the procedure runs it
- One machine has no failover, so a major upgrade there holds that part's writes under PgBouncer `PAUSE` inside the window while `pg_upgrade` runs
- Apply after the merge runs `pg_upgrade --check --swap` against the running server, so the window starts no conversion that check refuses

### [25.3]-[BACKUP]

Backup is no app request: each form of a stateful member states how it backs up, and `backup` of an environment states where. With no target, a plan warns.

Target:
- Each environment backs up into `<backend>-<environment>-backup` at the vendor its `backup` value names
- With no `backup` value, the target is the state vendor where its buckets are versioned under a default object lock, which R2 is not
- R2 keeps no earlier version, and its lock refuses a replace and halts `filer.backup` at it, so an R2 state vendor holds no `backup` bucket
- Target sits in its environment's machines' location
- Bucket under `backup` is a resource the backend's unit creates
- Bucket is versioned under a governance lock of the horizon plus 2 days
- One key writes it, with no governance bypass, and every object carries `Content-MD5` or a checksum header
- B2 key holding `writeFiles` hides a file by a plain `DELETE` with no `deleteFiles`, and the governance lock keeps each hidden version
- Lifecycle rule deletes a version a day after its lock ends
- Horizon is 7 days, and `horizon` of the vendor value raises it
- Further targets are verified copies, never a second repository
- Backblaze B2 is a form of a `backup` bucket alone, and of no app's `bucket` and no store
- B2 answers 501 `NotImplemented` to every conditional write, and its own page lists none
- Check refuses a backend named `b2` or starting `b2-` where B2 holds any of its buckets, naming Backblaze's reserved prefix

Each stateful form backs up so:

| [INDEX] | [FORM]            | [METHOD]                                                                   |
| :-----: | :---------------- | :------------------------------------------------------------------------- |
|  [01]   | PostgreSQL        | Continuous WAL archive and a daily full backup with `verify` by pgBackRest |
|  [02]   | Valkey            | Daily `valkey-cli --rdb` as a user of `-@all +replconf +sync +ping`        |
|  [03]   | SeaweedFS         | `weed filer.backup` with no `-doDeleteFiles`                               |
|  [04]   | Hosted bucket     | Daily pass of the engine's transfer by the maintenance job                 |
|  [05]   | Hosted PostgreSQL | Daily `pg_dump -Fc`, beside its vendor's own point in time                 |

PostgreSQL:
- WAL archiving is standing configuration of the instance: an `archive_command`, and pgBackRest inside its image
- `archive_timeout = 60s` bounds the archive's lag
- `archive-push-queue-max` is the instance's headroom, so a failing archive drops WAL past it in place of filling the instance's project
- WAL so dropped breaks point-in-time recovery until the next full backup
- Base backups run from a timer the supervisor driver writes per stateful instance, since the engine is no resident watcher
- `verify` of pgBackRest runs after each backup, and `expire` after each with `repo1-retention-full-type=time`
- Repository settings are `repo-bundle`, `repo-block`, `process-max=4`, and encryption
- Release 2.60.1 of pgBackRest accepts 19.0, since its unreleased flag for 19 accepts 19.0's catalog version
- `stanza-create`, `check`, a full backup, `verify`, and a point-in-time restore of 2.60.1 ran on 19.0

Hosted bucket:
- Maintenance job runs one pass of the transfer of section 25.6 from each hosted bucket into the backup bucket under `buckets/<bucket>/`
- Key the source deleted becomes a delete marker there, so a restore reads the bucket's versions as of a time

SeaweedFS:
- Backup bucket keeps each object's earlier versions apart from the source's deletes
- `-doDeleteFiles` would delete in the destination while the backup key holds no delete, and a mirrored tree is no restore point
- Writer removes no restore point, and expiry alone owns retention

Reporting:
- Each member's driver reports its recovery interval, granularity, lag, newest generation, lock, verified copies, and newest tried restore
- `plan` prints those per instance, and no backend-wide point in time is claimed
- Each stateful instance's driver exports `zirbana_backup_age_seconds` at each backup to its environment's metric store
- It exports `zirbana_restore_tried_age_seconds` at each tried restore
- Derived rule per stateful instance pages above 26 hours of either age

### [25.4]-[RESTORE]

Every app's databases on one instance share its disk, WAL, restore point, and crash, which the plan prints beside each request the instance holds, and an instance with `serves` splits them.

Commands:

| [INDEX] | [COMMAND]                                               | [RESTORES]                                      |
| :-----: | :------------------------------------------------------ | :---------------------------------------------- |
|  [01]   | `zirbana restore <environment> <instance> --to <time>`  | Instance in place, by pgBackRest's `--delta`    |
|  [02]   | `zirbana restore <environment> <app>.<key> --to <time>` | One database through an instance beside its own |

Restore of one database restores its instance beside it, or under a hosted form takes its vendor's branch at that time, copies the database into a new database the engine makes with its own settings and grants, and swaps it in by rename, keeping the old one:
- `--to` takes a time, `latest`, or a release
- Each restore stages first and prints the structure fingerprint against the declaration
- It lists, before it acts, the receipts, acknowledgments, and jobs other databases hold of rows it drops
- It reconciles each named queue and relay transfer it crosses with another database or instance
- Mover reopens each source of the restored database from its high-water
- It lists the external sends it removed and the directory's users made after its time, and writes a record
- No causal order across databases is promised
- Independent restores leave work accepted elsewhere, which no window repairs, and a rerun's same ids keep its own resends single
- Restore of every database of an environment to one point is the coordinated form

Tried restores:
- Maintenance job restores each instance's newest generation from the bucket alone by a plain restore
- It replays to the end of the archive and runs `pg_amcheck --install-missing --all --heapallindexed --checkunique`
- It records each tried restore, and alternates between targets
- It runs on a hosted runner where the generation's size and WAL fit the free disk `df` reads
- Else it runs on an expiring machine of the environment's machine vendor in its location, sized from the generation and deleted after
- With owned machines alone it runs on the one with most room, listed as shared
- It never runs on a `github.runner()`, and the plan prices its download

### [25.5]-[MOVES]

Change of a stateful instance's machine or form is a move the plan derives, shows with its phase, copies at the apply that follows the merge, and cuts over inside its environment's window, the merge being its consent. No `moves` row, `at`, or migration file exists: such a row restates the diff that already changed the form or machine, and a dated row is a migration file under another name.

Move runs in order, resuming from its recorded phase after an interruption:
1. Engine records source and target, apart from later definition changes
2. It creates the target and makes the initial copy by the pair's method, and verifies it
3. Each process whose values change starts against the target's roles, held `NOLOGIN` until the final copy verifies
4. It fences the source's writes at the server: `NOLOGIN` and termination, and PgBouncer `PAUSE`
5. It verifies the final copy against the source's catalog
6. It repoints connections, and retires the source with its volume and backups

Methods by pair:

| [INDEX] | [PAIR]                                           | [METHOD]                                                                          |
| :-----: | :----------------------------------------------- | :-------------------------------------------------------------------------------- |
|  [01]   | PostgreSQL between machines at one major         | Physical standby, promoted at cutover                                             |
|  [02]   | PostgreSQL to or from a vendor, or across majors | Logical replication `FOR ALL TABLES, ALL SEQUENCES`, sequences carried at cutover |
|  [03]   | PostgreSQL into an operator form                 | Row [02]'s method, the target made by the operator's schema-only import           |
|  [04]   | Valkey                                           | `REPLICAOF`, `FAILOVER`, and `CLIENT KILL TYPE normal` on the source              |
|  [05]   | Object storage                                   | Engine's transfer of section 25.6, then one pass with each key's writes revoked   |
|  [06]   | Cache                                            | None                                                                              |

Rules:
- Logical moves carry sequences by `REFRESH SEQUENCES` at cutover where the target runs 19 or later
- Target of an older major takes `setval` of each of the source's `pg_sequences` inside the fence, since its subscriber drops the publication's sequences without a word
- Move into CloudNativePG is an `initdb.import` with `schemaOnly: true` from an `externalClusters` entry naming the source, and a `Subscription` to the publication the engine makes on the source
- Engine runs the sequence step on the CloudNativePG primary at cutover
- Operator's `Publication` holds no sequences, and its managed subscription refreshes none
- CloudNativePG advises against `pg_basebackup` from a source outside Kubernetes, so a move into it at one major takes no physical standby
- Logical replication is refused while the source holds a large object, an unlogged table, or a table with no replica identity, each named
- Logical replication is refused where the release also changes structure
- Derived move whose method cannot carry every record the source holds is refused, naming each kind it loses
- Such a move runs only where `move: 'import'` states that loss
- `instance(<part>, <name>, { move })` states another method from `physical`, `logical`, `copy`, and `import`, and declares only that field
- Physical and logical streaming are separate methods, Zitadel's import carries no passkey, and Neon's subscription dials the source
- Diff that reverts the change while the move is unfinished is refused by name
- Move to a vendor opens the source's port at its machine vendor's firewall to the target region's published addresses for the move's life
- That port serves under a certificate the engine orders
- `zirbana delete <instance>` deletes a retired source only after the target's first tried restore
- It removes a retired R2 source's lock rule before emptying the bucket, since R2 empties no bucket while one stands
- `move` of a bucket instance is refused, since object storage moves by one method

Change of a queue's home is a phase of its database's move. The old home stops admitting, and sends there commit into its outbox; every old delivery is fenced, records change, and the mover resumes once the target is verified. The move carries waiting and finished jobs, receipts with their acceptance numbers, the high-water, slots, operations, waits, and events with their ids, since a retry after cutover meets its receipt only where receipts moved.

### [25.6]-[TRANSFER]

Object storage moves by the engine's own transfer, one form for every pair of SeaweedFS, RustFS, and R2, and for the daily copy of a hosted bucket:
- Every call is presigned by `rusty-s3` and sent by `hyper`, as every other object call of the engine
- Pass lists source and target with `ListObjectsV2` and walks both lists once together, in S3 byte order
- Pass refuses a listing whose keys do not rise
- Each listing splits into ranges at keys of the pass before, one range per processor of the job's machine
- Key is copied where the target lacks it, its size or `ETag` differs, or the source's `Last-Modified` is not 2 s before the target's
- Each `Last-Modified` is read against its own server's `Date`, and 2 s are the whole seconds of both `Date` headers
- Key the target holds and the source lacks is deleted at the target
- Every read carries `If-Match` of the listed `ETag`, and a key answering 412 waits for the next pass
- Object is copied part for part as the source stores it, so the target's `ETag` equals the source's
- Single part is one `PutObject` whose `Content-MD5` is its `ETag` where that is 32 hex digits, else the MD5 of a first read
- Multipart object takes `x-amz-mp-parts-count` from `HeadObject ?partNumber=1`, and each part is read by `partNumber` twice: once for its MD5, once into `UploadPart` with it
- Answered part `ETag` other than the MD5 sent retries the key
- Each copy keeps `Content-Type`, `Cache-Control`, `Content-Disposition`, `Content-Encoding`, `Content-Language`, `Expires`, and every `x-amz-meta-` header, and adds none
- Target's listing is the record of what was copied, and no manifest exists
- Passes run unfenced while each copies fewer bytes than the one before, then one pass runs behind the fence
- Move verifies when a fenced pass finds nothing to copy and nothing to delete
- R2 refuses parts of unequal size, so a move into R2 stops before its fence naming each key whose parts differ
- Move of a locked bucket writes each key once at its target, which the target's lock accepts as each key is new there
- Target lock refusing a pass's write or delete stops the move naming that key
- Each end takes a key pair of the move's own, made as a need's key and removed at the move's end

Where passes run:
- Passes of a move run as the own job `zirbana.move.<hash>` of the engine's copy, between applies, and each apply records its phase
- Its machine holds the source's self-hosted end, else the target's, else is the environment's machine with most free memory
- Under `'cluster'` it runs on the node holding the instance's pod and reaches the instance at its Service
- Self-hosted end on its machine is reached at its loopback port, and a remote end at its `ENDPOINT`
- Plan prints each move's passes, keys and bytes left, the last pass's length as its window of refused writes, and its operations priced at the target
- R2 serves `CopyObject` within one endpoint alone, and a jurisdiction's endpoint reaches no bucket outside it, so no move copies server side
- Neither SeaweedFS nor R2 holds `PutBucketReplication`, and `weed filer.sync` serves SeaweedFS pairs alone

### [25.7]-[WINDOWS]

One procedure runs every step that pauses an instance's writes, inside its environment's `window`:
- Pausing steps are a move's cutover, a `major` upgrade, and a recreate a new image, a `postmaster` setting, or an immutable Valkey setting needs
- Valkey takes every other setting by `CONFIG SET` at the apply, `maxmemory` among them
- Each step is prepared at the apply after its merge
- Preparing makes and copies a move's target, pulls both images, runs `pg_upgrade --check`, and creates a new container left unstarted
- Release operation that prepared it ends `released`, and the step waits recorded beside the move's phase
- Window is the stated `window`, else the hour of the day the environment's stateful instances took fewest writes
- Writes are counted over the days the metric store holds, up to 28
- Writes are PostgreSQL's `postgresql.operations` of `ins`, `upd`, `del`, and `hot_upd` and Valkey's `redis.commands.processed`
- Derived window is recorded, and every plan of a named environment prints it with its writes and the busiest hour
- Environment with no recorded writes runs each step at the apply
- Each step pauses at the hour inside the window its own instance took fewest writes
- Relay starts the environment's release job at that hour, which resumes the step as an operation with receipts
- Step whose last hour took more writes than the busiest hour the store holds waits for the window's next hour, and the drift issue names it
- Under `'machine'` a restart and a major upgrade hold writes under PgBouncer `PAUSE`, and a move fences as its method states
- Under `'cluster'` standbys update first, and the primary switches over to an updated standby inside the window
- While a logical move waits, a release that changes its source's structure is refused by name
- `local` and preview copies run each step at the apply, since their parts serve the session or pull request that made them

Hosted forms write the window into their vendor's maintenance window at every apply:

| [INDEX] | [FORM]            | [FIELD]                               | [TAKES]                                                  |
| :-----: | :---------------- | :------------------------------------ | :------------------------------------------------------- |
|  [01]   | `neon.postgres()` | `maintenance_window`                  | Window as it is, a derived one on every weekday          |
|  [02]   | `aiven.cache()`   | `maintenance_dow`, `maintenance_time` | Window's weekday of fewest writes, at the window's start |

- Neon's `maintenance_window` holds `weekdays`, `start_time`, and `end_time`
- Window a hosted form's vendor cannot hold inside its stated hours is refused by name, naming the vendor's fixed length
- Steps the engine starts on a hosted instance take the window as on a machine

## [26]-[COMMANDS]

Commands of the engine, what `plan` prints, how `apply` bounds its changes, how each command logs, and how each exits.

### [26.1]-[SET]

Commands of the engine, each a command a person types and a call of the declaring package an agent can make:

| [INDEX] | [COMMAND]                                          | [DOES]                                                                     |
| :-----: | :------------------------------------------------- | :------------------------------------------------------------------------- |
|  [01]   | `zirbana plan [environment]`                       | Prints what an apply of that environment would change, and changes nothing |
|  [02]   | `zirbana apply [environment]`                      | Prints its plan, then makes that environment match the definition          |
|  [03]   | `zirbana up`                                       | Starts the parts this directory's apps need, for a working session         |
|  [04]   | `zirbana emit`                                     | Prints the document the definition produces                                |
|  [05]   | `zirbana generate`                                 | Writes the workflow file                                                   |
|  [06]   | `zirbana connect <name>`                           | Opens a shell on a machine, a client on a part, or the dashboards          |
|  [07]   | `zirbana logs <name>`                              | Reads logs of a machine, part, app, or daemon                              |
|  [08]   | `zirbana exec <app> -- <command>`                  | Runs one command with that app's values set                                |
|  [09]   | `zirbana sandbox <part or image>`                  | Makes a container outside every environment                                |
|  [10]   | `zirbana unlock <unit>`                            | Removes a crashed run's lock on a unit's stored state, naming its holder   |
|  [11]   | `zirbana delete <name>`                            | Deletes a retired instance, after its target's first tried restore         |
|  [12]   | `zirbana rollback <environment> [--to <release>]`  | Applies a kept release of that environment                                 |
|  [13]   | `zirbana restore <environment> <name> --to <time>` | Restores an instance or one database to a time                             |
|  [14]   | `zirbana ci <job>`                                 | Runs a job of the generated workflow                                       |
|  [15]   | `zirbana session serve`, `zirbana session attach`  | Runs the session process, and holds a test process's place on it           |
|  [16]   | `zirbana tend [--system]`                          | Sweeps the engine's folder of this computer once                           |

### [26.2]-[PLAN]

`plan` and `apply` take the environment as their one positional argument, `local` where none is given, since `local` is the one environment every definition holds:
- Environments the document lacks are refused, naming `local` and each environment it holds
- `plan` installs and starts nothing, since a plan prints what an apply would change and changes nothing
- Where Docker does not answer, a plan of `local` prints `containers: planned once Docker answers` in place of its container rows
- Backends with no container start no guest and install no Docker, at plan and at apply
- Plans of a named environment read its secret store and refuse each missing secret by name, and change nothing there
- `plan` exits 0 whether or not it names changes, with the changes printed, since a change is no failure
- `terraform plan` exits 0 the same way unless asked for a detailed code
- `plan` prints text, and JSON under `--json`, as `terraform plan` and `pulumi preview` do
- Each plan states each app's build input and which case rebuilds it

Each text row is `<thing> <name>: <said>`, and each JSON row holds `thing`, `name`, and the said value under its own key:

| [INDEX] | [THING]     | [ROW_OF]                                                    |
| :-----: | :---------- | :---------------------------------------------------------- |
|  [01]   | `engine`    | This engine's version and its copy in the engine's folder   |
|  [02]   | `timer`     | Timer that runs `tend`                                      |
|  [03]   | `image`     | Image a container or app pulls, named by its routes         |
|  [04]   | `network`   | Docker network                                              |
|  [05]   | `volume`    | Docker volume                                               |
|  [06]   | `container` | Docker container                                            |
|  [07]   | `daemon`    | Supervised job                                              |
|  [08]   | `instance`  | Part instance, by its name, its member's, or its category's |
|  [09]   | `process`   | Process of an app, as `<app>.<process>`                     |

Plans of `local` print each change as its act: `start`, `restart`, `unchanged`, `pull`, `create`, `recreate`, `update`, `remove`, `load`, `reload`, or `write`:
- On a Mac its first line is `guest: <act>`, the Linux guest started, restarted for an edit, or unchanged
- Containers a guest restart stops are rows of `restart` before every other row
- `engine <version> <scope>` is `write` or `unchanged`, and `timer <name>` is `load`, `reload`, `write`, or `unchanged`, one of each per scope
- JSON holds `guest`, `restarted`, `engine`, `containers`, and `daemons`, `containers` null where Docker does not answer

Plans of a named environment print where each thing runs as placement places it, sorted by thing and then name:
- Processes name each machine with their replica count, as `on box (2), web (1)` and in JSON `"on": {"box": 2, "web": 1}`
- Processes print what they run where they state an `entry`, `once` where they run to completion, and each of `memory`, `cpus`, and `gpus` they state
- Every other thing names its one machine, `on web` and `"on": "web"`, or its vendor, `at <vendor>` and `"at": "<vendor>"`
- Each image a placed container or a placed app pulls prints its routes and digest, as `image ghcr.io/<owner>/<name>:1 signed by ghcr.io: at sha256:<digest>`
- Signed image names its signing host alone, in text, JSON, and `Debug` alike, and never its credential
- Each route, stated or derived, prints by its host, as `route search.example.com/api: to portfolio.web`, and in JSON under `routes`
- JSON holds those rows under `placed`

### [26.3]-[APPLY]

- `apply` prints its plan, then carries it out
- `apply` makes at most as many changes at once as its bound: `--parallel <n>` where stated, else `std::thread::available_parallelism`
- Pulumi and Compose spell that bound `--parallel`, and a bound of 0 is refused as usage
- Commands take every bound from their caller, and `plan` bounds its reads by this computer's processors

### [26.4]-[LOGGING]

- Each command logs to standard error: warnings by default, information under `-v`, debugging under `-vv`, and nothing under `-q`
- `-v` and `-q` are global and exclusive, as `clap-verbosity-flag` gives them, and its level is the default directive of `EnvFilter`
- `ZIRBANA_LOG` holds `tracing-subscriber` filter directives, which replace that level wherever the variable holds one
- Empty `ZIRBANA_LOG` keeps the level, and a value that holds no filter is refused as usage
- `ZIRBANA_LOG` takes the product's `ZIRBANA_` prefix, so a consumer's `RUST_LOG` reaches no engine
- Failed commands write `error:` and their chain of causes to standard error under every level

### [26.5]-[EXIT]

Commands that succeed exit 0, as do `--help` and `--version`. A failed command exits with the `sysexits` code of its cause:

| [INDEX] | [CODE] | [NAME]        | [CAUSE]                                                                               |
| :-----: | :----- | :------------ | :------------------------------------------------------------------------------------ |
|  [01]   | 64     | `USAGE`       | Argument the parser refuses, an environment or app the definition lacks, a filter     |
|  [02]   | 65     | `DATAERR`     | Document refused, a failed build, an unread share or record, an undecoded credential  |
|  [03]   | 66     | `NOINPUT`     | No definition in this directory                                                       |
|  [04]   | 69     | `UNAVAILABLE` | Docker, a machine, a vendor, or the secret store not answering, or a step not reached |
|  [05]   | 70     | `SOFTWARE`    | Fault of the engine itself                                                            |
|  [06]   | 71     | `OSERR`       | This computer's facts unread                                                          |
|  [07]   | 73     | `CANTCREAT`   | Docker object another project holds under a wanted name                               |
|  [08]   | 75     | `TEMPFAIL`    | Lock another run holds, an image moved under its pin, a loopback port Docker holds    |
|  [09]   | 76     | `PROTOCOL`    | Answer the engine cannot read                                                         |
|  [10]   | 77     | `NOPERM`      | Key, token, or host key refused                                                       |
|  [11]   | 78     | `CONFIG`      | Both definition files, a failed definition, a missing secret, an untunnelled Docker   |

- File or socket errors exit with the code their I/O kind maps to
