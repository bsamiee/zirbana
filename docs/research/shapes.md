# [SHAPES]

Inventory of every shape a consumer can state, read from the specs on 2026-11-24 before phase [03] of `STANDARD.md` section 06: each builder and its fields, the closed sets of words, the identities a document holds, the rules a document can break, the values written as text with a unit or a format, what the specs leave unstated, and where the files read disagree. Files read: `SHAPE.md` whole, `DESIGN.md` sections 03 to 13 and 16, `BRIEF.md` sections 04, 05, and 10, `ARCHITECTURE.md` sections 04.1, 06.5, and 08, `STANDARD.md` whole, and `crates/types/src/document.rs`. A citation is `FILE:line`, where `SHAPE`, `DESIGN`, `BRIEF`, `ARCH`, and `STANDARD` are the files of `docs` and `document.rs` is the code. This file records facts and decides nothing: no row fills a gap or proposes a type. Citations into `crates/types/src/app.rs`, `account.rs`, `document.rs`, `environment.rs`, and `local.rs`, and bare line numbers of those files, read the tree at `9bcbca3`, before commit `77f5231` moved them to `crates/document/src`.

## [01]-[BUILDERS]

Every builder a consumer calls on the declare and test planes. A module of "None shown" means no import line of any sketch names it.

| [INDEX] | [BUILDER]           | [MODULE]                                    | [POSITIONAL]                                          | [GIVES]                                              | [SKETCH]                                |
| :-----: | :------------------ | :------------------------------------------ | :---------------------------------------------------- | :--------------------------------------------------- | :-------------------------------------- |
|  [01]   | `backend`           | `zirbana`, SHAPE:76                         | Name                                                  | The backend, a default export or the input of `emit` | SHAPE:88, 231, 250, 566, 573            |
|  [02]   | `environment`       | `zirbana`, SHAPE:76                         | Name                                                  | Environment value                                    | SHAPE:97, 116, 252, 288, 301, 334       |
|  [03]   | `machine`           | `zirbana`, SHAPE:76                         | Name, then capacity: a vendor value or an `ssh` value | Machine value                                        | SHAPE:85, 248                           |
|  [04]   | `ssh`               | `zirbana`, SHAPE:244                        | None, one object `{ host, user }`                     | Capacity of an owned machine                         | SHAPE:103, 248                          |
|  [05]   | `app`               | `zirbana`, SHAPE:167                        | Name, then source                                     | App value                                            | SHAPE:171, 187-194, 329                 |
|  [06]   | `node`              | `zirbana`, SHAPE:167                        | Folder                                                | Source value                                         | SHAPE:171, 187, 188, 193                |
|  [07]   | `python`            | None shown                                  | Folder                                                | Source value                                         | SHAPE:189, DESIGN:737                   |
|  [08]   | `dotnet`            | None shown                                  | Project file                                          | Source value                                         | SHAPE:190, DESIGN:738                   |
|  [09]   | `rust`              | None shown                                  | Folder                                                | Source value                                         | SHAPE:191, DESIGN:739                   |
|  [10]   | `files`             | None shown                                  | Folder                                                | Source value                                         | SHAPE:192, 193, DESIGN:740, 741         |
|  [11]   | `image`             | None shown                                  | Reference                                             | Source value                                         | SHAPE:194, DESIGN:742                   |
|  [12]   | `setting`           | `zirbana`, SHAPE:167                        | Default value                                         | Setting value                                        | SHAPE:176, 206, 330                     |
|  [13]   | `secret`            | `zirbana`, SHAPE:167                        | None                                                  | Secret value                                         | SHAPE:176, 330                          |
|  [14]   | `postgres`          | `zirbana`, SHAPE:167, 524                   | None, one options object                              | Part request, and a member when passed uncalled      | SHAPE:124, 173, 292, 305, 379, 386, 527 |
|  [15]   | `bucket`            | `zirbana`, SHAPE:167                        | None                                                  | Part request                                         | SHAPE:174                               |
|  [16]   | `cache`             | `zirbana`, SHAPE:167                        | None                                                  | Part request                                         | SHAPE:174, DESIGN:347                   |
|  [17]   | `stream`            | `zirbana`, SHAPE:167                        | None                                                  | Part request                                         | SHAPE:174                               |
|  [18]   | `queue`             | `zirbana`, SHAPE:167                        | Name, optional                                        | Part request, named when given a name                | SHAPE:169, 174                          |
|  [19]   | `container`         | `zirbana`, SHAPE:229, 244                   | Name                                                  | Container value                                      | SHAPE:234, 256, 353                     |
|  [20]   | `daemon`            | `zirbana`, SHAPE:229, 244                   | Name                                                  | Daemon value                                         | SHAPE:235, 254                          |
|  [21]   | `ephemeral`         | None shown                                  | None                                                  | Lifetime value                                       | SHAPE:279                               |
|  [22]   | `expiring`          | `zirbana`, SHAPE:229                        | Time                                                  | Lifetime value                                       | SHAPE:234, 279, 386                     |
|  [23]   | `stable`            | None shown                                  | None                                                  | Lifetime value                                       | SHAPE:279                               |
|  [24]   | `file`              | `zirbana`, SHAPE:244                        | Path                                                  | Where a daemon's program comes from                  | SHAPE:254, 270                          |
|  [25]   | `instance`          | None shown                                  | Member, then name                                     | Instance row of an environment                       | SHAPE:124, 292, 305, DESIGN:449         |
|  [26]   | `place`             | None shown                                  | Process, then machine                                 | Placement row                                        | SHAPE:140, 291                          |
|  [27]   | `route`             | None shown                                  | Zone, then target                                     | Route row                                            | SHAPE:141, 293, 294, 319                |
|  [28]   | `set`               | None shown                                  | App, then a map of values                             | Settings row                                         | SHAPE:142, 336                          |
|  [29]   | `part`              | None shown                                  | Name                                                  | Composed part, outside the first build (SHAPE:358)   | SHAPE:352                               |
|  [30]   | `rustfs`            | None shown                                  | None                                                  | Member value                                         | SHAPE:122                               |
|  [31]   | `fixture`           | `zirbana/test`, SHAPE:525, 533              | Part value, or `fixtures.<key>` of an accessor        | A fixture for one scope                              | SHAPE:527, 536, 537                     |
|  [32]   | `sandbox`           | Unstated: "a call of the declaring package" | Part value or image                                   | A sandbox                                            | SHAPE:376, 386, DESIGN:1070             |
|  [33]   | `emit`              | Python and C# declaring packages            | Backend                                               | The printed document                                 | SHAPE:566, 573, 591                     |
|  [34]   | `hetzner.server`    | `zirbana/hetzner`, SHAPE:81                 | None, one options object                              | Machine capacity                                     | SHAPE:85, 564, 571                      |
|  [35]   | `cloudflare.zone`   | `zirbana/cloudflare`, SHAPE:78              | Domain                                                | Zone value                                           | SHAPE:86                                |
|  [36]   | `cloudflare.r2`     | `zirbana/cloudflare`, SHAPE:78              | None                                                  | Form value, under `forms`                            | SHAPE:121                               |
|  [37]   | `github.repository` | `zirbana/github`, SHAPE:80                  | None, one options object                              | Account repository                                   | SHAPE:90                                |
|  [38]   | `tailscale.tailnet` | `zirbana/tailscale`, SHAPE:82               | None                                                  | Account private network                              | SHAPE:92                                |
|  [39]   | `doppler.project`   | `zirbana/doppler`, SHAPE:79, 246            | Name                                                  | Account secret store                                 | SHAPE:93, 251                           |
|  [40]   | `backblaze.b2`      | `zirbana/backblaze`, SHAPE:77, 245          | Bucket                                                | Account store of state, and an environment's backup  | SHAPE:94, 123, 251                      |

- The six vendor modules of the sketches stand for whichever vendors a project uses (SHAPE:3)
- `postgres` is called as a request (`postgres({...})`, SHAPE:173) and passed uncalled as a member (`instance(postgres, ...)`, SHAPE:124), where the member `rustfs` is called (`rustfs()`, SHAPE:122)
- Python takes positionals and then keyword arguments, and C# names each builder in PascalCase with named arguments (SHAPE:564-573, 593, 595)
- Each command is a call of the declaring package and a tool an agent can call (SHAPE:386), and only `sandbox` and `emit` are drawn as calls: `plan`, `apply`, `up`, `generate`, `connect`, `logs`, and `exec` have no call drawn (SHAPE:366-376)
- `zirbana.schema.json` states per builder its name, module, positional fields, reference fields and their kind, closed sets, defaults, the forms that support each option, and a member's outputs (ARCH:196)

Builders of the worker library, which no document holds: its link to a backend is plain data, and nothing of a worker reaches a deploy (SHAPE:464, 516).

| [INDEX] | [BUILDER]  | [MODULE]                                                      | [POSITIONAL]                              | [SKETCH]                      |
| :-----: | :--------- | :------------------------------------------------------------ | :---------------------------------------- | :---------------------------- |
|  [01]   | `worker`   | `@zirbana/worker`, `zirbana_worker`, `Zirbana.Worker.Workers` | Name                                      | SHAPE:432-436, 613, 628       |
|  [02]   | `queue`    | Same                                                          | Accessor value, or `{ store, url, name }` | SHAPE:428, 429, 448, 466, 612 |
|  [03]   | `memory`   | Same                                                          | None                                      | SHAPE:430, 485                |
|  [04]   | `stream`   | Same                                                          | Accessor value                            | SHAPE:434                     |
|  [05]   | `schedule` | Same                                                          | Cron expression                           | SHAPE:435, 487                |
|  [06]   | `send`     | Same                                                          | Queue, then payload                       | SHAPE:449, 616, 629           |
|  [07]   | `run`      | Same                                                          | Workers                                   | SHAPE:438, 617, 630           |

## [02]-[FIELDS]

Rule [08] of `SHAPE.md` section 02 states that identity and source are required and every other field has a default (SHAPE:54), and `DESIGN.md` states that each field has a default (DESIGN:82). A [REQUIRED] cell of "Unstated" means no line says whether that field can be left out. A [REFERS_TO] cell names the kind a field holds by passing a value, under rule [02] (SHAPE:48).

### [02.1]-[BACKEND]

| [INDEX] | [FIELD]               | [ACCEPTS]                                    | [REQUIRED]                                          | [DEFAULT]                                                                   | [REFERS_TO]  | [SOURCE]              |
| :-----: | :-------------------- | :------------------------------------------- | :-------------------------------------------------- | :-------------------------------------------------------------------------- | :----------- | :-------------------- |
|  [01]   | Name, positional      | A name                                       | Required, SHAPE:54                                  | None                                                                        | None         | SHAPE:88, 105, 581    |
|  [02]   | `account`             | Object of the six rows below                 | Not with `local` alone, SHAPE:110                   | None, DESIGN:93                                                             | None         | SHAPE:89              |
|  [03]   | `apps`                | App values                                   | Unstated                                            | None, DESIGN:93                                                             | App          | SHAPE:96              |
|  [04]   | `environments`        | Environment values                           | Unstated                                            | None, DESIGN:93                                                             | Environment  | SHAPE:97              |
|  [05]   | `local`               | `{ docker, containers, daemons }`            | No                                                  | "`local` exists unstated", DESIGN:93                                        | None         | SHAPE:232, 262        |
|  [06]   | `account.repository`  | One vendor value, `github.repository({...})` | Unstated                                            | Unstated                                                                    | Vendor value | SHAPE:90, DESIGN:94   |
|  [07]   | `account.zones`       | Zone values                                  | Unstated                                            | Unstated                                                                    | Zone         | SHAPE:91, DESIGN:94   |
|  [08]   | `account.network`     | One vendor value, `tailscale.tailnet()`      | Optional, SHAPE:106                                 | None: machines reached at their public address, SHAPE:106, DESIGN:94        | Vendor value | SHAPE:92              |
|  [09]   | `account.secrets`     | One vendor value, `doppler.project(name)`    | Unstated                                            | Unstated                                                                    | Vendor value | SHAPE:93, 107         |
|  [10]   | `account.store`       | One vendor value, `backblaze.b2(bucket)`     | "any environment with machines needs it", SHAPE:109 | Files under the user's home, for `local` alone, DESIGN:94                   | Vendor value | SHAPE:94, 109         |
|  [11]   | `account.registry`    | One vendor value, none drawn                 | Stated under `scheduling: 'cluster'`, SHAPE:111     | A tunnelled registry under `'machine'`, no account resource, DESIGN:883-884 | Vendor value | SHAPE:111, DESIGN:885 |
|  [12]   | `local.docker`        | `{ cpus, memory, start }`                    | No: Docker works with no `local` row, SHAPE:264     | Guest sized for builds, DESIGN:481                                          | None         | SHAPE:233, 265        |
|  [13]   | `local.docker.cpus`   | A number, `4`                                | No                                                  | Sized for builds, no number stated, DESIGN:481                              | None         | SHAPE:233             |
|  [14]   | `local.docker.memory` | A size, `'8GiB'`                             | No                                                  | Sized for builds, no size stated, DESIGN:481                                | None         | SHAPE:233             |
|  [15]   | `local.docker.start`  | `'login'`                                    | No                                                  | Engine starts Docker on first use, DESIGN:649, 656                          | None         | SHAPE:233, 265        |
|  [16]   | `local.containers`    | Container values                             | No                                                  | None                                                                        | Container    | SHAPE:234             |
|  [17]   | `local.daemons`       | Daemon values                                | No                                                  | None                                                                        | Daemon       | SHAPE:235             |

- `docker` of `local` owns "Size, mounts, and ports of a guest system, and when Docker starts" (DESIGN:490), and no field for mounts or ports is drawn

### [02.2]-[ENVIRONMENT]

| [INDEX] | [FIELD]          | [ACCEPTS]                            | [REQUIRED]                                                                  | [DEFAULT]                                                                    | [REFERS_TO]          | [SOURCE]                 |
| :-----: | :--------------- | :----------------------------------- | :-------------------------------------------------------------------------- | :--------------------------------------------------------------------------- | :------------------- | :----------------------- |
|  [01]   | Name, positional | A name                               | Required, SHAPE:54                                                          | None                                                                         | None                 | SHAPE:116, 585           |
|  [02]   | `machines`       | Machine values                       | Unstated                                                                    | None, SHAPE:130                                                              | Machine              | SHAPE:117, 130           |
|  [03]   | `on`             | Machine value                        | Required with several machines under `'machine'`, refused under `'cluster'` | Its one machine, SHAPE:131, DESIGN:96                                        | Machine              | SHAPE:118, 131, 309, 315 |
|  [04]   | `hosting`        | `'self'`, `'vendor'`                 | No                                                                          | `'self'`, SHAPE:132                                                          | None                 | SHAPE:119, 132           |
|  [05]   | `scheduling`     | `'machine'`, `'cluster'`             | No                                                                          | `'machine'`, SHAPE:133                                                       | None                 | SHAPE:120, 133           |
|  [06]   | `servers`        | Machine values                       | Under `'cluster'`                                                           | Its one machine, SHAPE:134, 317                                              | Machine              | SHAPE:134, 304           |
|  [07]   | `forms`          | Form values                          | No                                                                          | None, SHAPE:135, and "Catalog defaults" in DESIGN:97                         | Form, a vendor value | SHAPE:121, 135           |
|  [08]   | `members`        | Member values                        | No                                                                          | Catalog defaults, SHAPE:136                                                  | Member               | SHAPE:122, 136, 159      |
|  [09]   | `backup`         | Form value of a store                | No                                                                          | None, and a plan warns, SHAPE:137, DESIGN:428                                | Vendor value         | SHAPE:123, 137           |
|  [10]   | `instances`      | `instance(member, name, {...})` rows | No                                                                          | Derived, SHAPE:138, 147                                                      | None                 | SHAPE:124, 138           |
|  [11]   | `apps`           | App values                           | No                                                                          | Every app, SHAPE:139, 146                                                    | App                  | SHAPE:139                |
|  [12]   | `place`          | `place(process, machine)` rows       | No                                                                          | None, SHAPE:140                                                              | None                 | SHAPE:140, 291           |
|  [13]   | `routes`         | `route(zone, target, {...})` rows    | No                                                                          | Derived when an app has one process with a port and one zone, SHAPE:141, 320 | None                 | SHAPE:141, 293           |
|  [14]   | `settings`       | `set(app, {...})` rows               | No                                                                          | Each app's own, SHAPE:142                                                    | None                 | SHAPE:142, 336           |
|  [15]   | `containers`     | Container values                     | No                                                                          | None, SHAPE:143                                                              | Container            | SHAPE:143, 256           |
|  [16]   | `daemons`        | Daemon values                        | No                                                                          | None, SHAPE:144                                                              | Daemon               | SHAPE:144, 254           |

### [02.3]-[ROWS_OF_AN_ENVIRONMENT]

| [INDEX] | [BUILDER]     | [FIELD]               | [ACCEPTS]                                                           | [REQUIRED]                                     | [DEFAULT]                                   | [REFERS_TO]             | [SOURCE]                   |
| :-----: | :------------ | :-------------------- | :------------------------------------------------------------------ | :--------------------------------------------- | :------------------------------------------ | :---------------------- | :------------------------- |
|  [01]   | `instance`    | Member, positional    | A member, written as the uncalled builder `postgres`                | Required                                       | None                                        | Member                  | SHAPE:124, 138             |
|  [02]   | `instance`    | Name, positional      | A name, `'main'`                                                    | Required                                       | None                                        | None                    | SHAPE:124, 138             |
|  [03]   | `instance`    | `on`                  | Machine value                                                       | No                                             | `on` of its environment, DESIGN:104         | Machine                 | SHAPE:124, 292, 311        |
|  [04]   | `instance`    | `major`               | A major, `19`                                                       | No                                             | The catalog's major at creation, DESIGN:105 | None                    | SHAPE:124, 151, DESIGN:449 |
|  [05]   | `instance`    | `serves`              | Apps or named requests                                              | Stated only by a second instance of one member | Every app, DESIGN:105                       | App, named request      | SHAPE:150, DESIGN:154      |
|  [06]   | `instance`    | A member's own values | "its own values", for a tuned instance                              | No                                             | Unstated                                    | None                    | SHAPE:138                  |
|  [07]   | `place`       | Process, positional   | A process of an app, `portfolio.processes.work`                     | Required                                       | None                                        | Process                 | SHAPE:291, 312             |
|  [08]   | `place`       | Machine, positional   | Machine value                                                       | Required                                       | None                                        | Machine                 | SHAPE:291                  |
|  [09]   | `route`       | Zone, positional      | A zone value, "never a host name as text alone"                     | Required                                       | None                                        | Zone                    | SHAPE:293, 319             |
|  [10]   | `route`       | Target, positional    | A process or container value                                        | Required                                       | None                                        | Process, container      | SHAPE:293, 294, 319        |
|  [11]   | `route`       | `host`                | Text, `'search'`                                                    | No                                             | Unstated                                    | None                    | SHAPE:294, 319             |
|  [12]   | `route`       | `path`                | Unstated                                                            | No                                             | Unstated                                    | None                    | SHAPE:319, 322             |
|  [13]   | `set`         | App, positional       | App value                                                           | Required                                       | None                                        | App                     | SHAPE:336, 341             |
|  [14]   | `set`         | Values, positional    | Map of a setting key of that app to a value, `{ logLevel: 'warn' }` | Required                                       | None                                        | Setting key of that app | SHAPE:336                  |
|  [15]   | `members` row | Member value          | `rustfs()`, which "takes its own values there"                      | None                                           | None                                        | None                    | SHAPE:122, 159             |
|  [16]   | `forms` row   | Form value            | `cloudflare.r2()`, one category taking that form                    | None                                           | None                                        | None                    | SHAPE:121, 135, DESIGN:185 |

- Routes are plain values of "hostname, port, health path, access policy" (DESIGN:298), and `route` is drawn with `host` and `path` alone (SHAPE:319)

### [02.4]-[APP]

| [INDEX] | [BUILDER]   | [FIELD]             | [ACCEPTS]                                                       | [REQUIRED]                         | [DEFAULT]                                | [REFERS_TO]   | [SOURCE]                   |
| :-----: | :---------- | :------------------ | :-------------------------------------------------------------- | :--------------------------------- | :--------------------------------------- | :------------ | :------------------------- |
|  [01]   | `app`       | Name, positional    | A name                                                          | Required, SHAPE:54                 | None                                     | None          | SHAPE:171, 583             |
|  [02]   | `app`       | Source, positional  | A base with a project folder, `files`, or `image`               | Required, SHAPE:54                 | None, DESIGN:100                         | None          | SHAPE:171, 197, DESIGN:100 |
|  [03]   | `app`       | `needs`             | Map of a key this app chose to a part request, unnamed or named | No                                 | None, DESIGN:101                         | Named request | SHAPE:172-175, 212-214     |
|  [04]   | `app`       | `settings`          | Map of a key to `setting(default)` or `secret()`                | No                                 | None, DESIGN:102                         | None          | SHAPE:176, 340             |
|  [05]   | `app`       | `processes`         | Map of a process name to a process row                          | No                                 | One `web` process, SHAPE:222, DESIGN:103 | None          | SHAPE:177-180              |
|  [06]   | Process row | `entry`             | A file of app code inside the built app, `'dist/server.js'`     | Unstated                           | Unstated                                 | None          | SHAPE:178, 218             |
|  [07]   | Process row | `port`              | A number, `3000`                                                | No: with none, no route, SHAPE:220 | None                                     | None          | SHAPE:178, 220             |
|  [08]   | Process row | `replicas`          | A count, `2`                                                    | No                                 | One, SHAPE:219, DESIGN:542               | None          | SHAPE:179, 219             |
|  [09]   | Process row | `keep`              | Keep value                                                      | No                                 | Boot, always, DESIGN:660, 661            | None          | DESIGN:103, 106            |
|  [10]   | `setting`   | Default, positional | A plain value, `'info'`, `'<url>'`                              | Unstated                           | None                                     | None          | SHAPE:176, 206, 340        |
|  [11]   | `secret`    | None                | None                                                            | None                               | None                                     | None          | SHAPE:176, 340             |

### [02.5]-[SOURCES]

| [INDEX] | [BUILDER] | [FIELD]               | [ACCEPTS]                                                        | [REQUIRED]                    | [DEFAULT]                                                 | [REFERS_TO] | [SOURCE]                   |
| :-----: | :-------- | :-------------------- | :--------------------------------------------------------------- | :---------------------------- | :-------------------------------------------------------- | :---------- | :------------------------- |
|  [01]   | `node`    | Folder, positional    | A package folder of a pnpm workspace                             | Required                      | None                                                      | None        | SHAPE:171, 199, DESIGN:736 |
|  [02]   | `node`    | `build`               | An argument list, `['pnpm', 'run', 'bundle']`                    | No                            | The package's `build` script, SHAPE:204, DESIGN:736       | None        | SHAPE:188, 204             |
|  [03]   | `node`    | `cache`               | A list of folders, `['.cache']`                                  | No                            | Unstated                                                  | None        | SHAPE:188, 205             |
|  [04]   | `node`    | `env`                 | Map of a variable its build reads to a setting value of that app | No                            | Unstated                                                  | Setting     | SHAPE:188, 206             |
|  [05]   | `python`  | Folder, positional    | A project folder of a uv workspace                               | Required                      | None                                                      | None        | SHAPE:189, DESIGN:737      |
|  [06]   | `python`  | `build`               | An argument list                                                 | No                            | None, DESIGN:737                                          | None        | DESIGN:737                 |
|  [07]   | `dotnet`  | Project, positional   | A project file, `'./apps/api/Api.csproj'`                        | Required                      | None                                                      | None        | SHAPE:190, DESIGN:738      |
|  [08]   | `rust`    | Folder, positional    | A crate folder                                                   | Required                      | None                                                      | None        | SHAPE:191, DESIGN:739      |
|  [09]   | `rust`    | `bin`                 | A binary name, `'tiler'`                                         | Unstated, drawn in every form | The default build is "The binary Cargo names", DESIGN:739 | None        | SHAPE:191, 199             |
|  [10]   | `files`   | Folder, positional    | A folder that needs no build, or the output folder of `from`     | Required                      | None                                                      | None        | SHAPE:192, 193, 210        |
|  [11]   | `files`   | `from`                | A source value of a base                                         | No                            | None                                                      | Source      | SHAPE:193, 210, DESIGN:741 |
|  [12]   | `image`   | Reference, positional | An image by digest                                               | Required                      | None                                                      | None        | SHAPE:194, 211, DESIGN:742 |

- `build`, `cache`, and `env` are named as "A source value's settings" with no base excluded (SHAPE:203, DESIGN:747), and the sketches draw them on `node` alone, `build` on `node` and `python` (DESIGN:736, 737)
- The default build is "the package's `build` script, `dotnet publish`, the binary Cargo names" (SHAPE:204), and Python's is None (DESIGN:737)

### [02.6]-[PART_REQUESTS]

| [INDEX] | [BUILDER]  | [FIELD]           | [ACCEPTS]                                                               | [REQUIRED]                        | [DEFAULT] | [REFERS_TO] | [SOURCE]              |
| :-----: | :--------- | :---------------- | :---------------------------------------------------------------------- | :-------------------------------- | :-------- | :---------- | :-------------------- |
|  [01]   | `postgres` | `extensions`      | A list of extension names, `['vector']`                                 | No                                | Unstated  | None        | SHAPE:173, DESIGN:392 |
|  [02]   | `postgres` | `structure`       | A folder of SQL in that app's folder, `'./sql'`, or `{ folder, allow }` | No                                | Unstated  | None        | SHAPE:173, 216, 217   |
|  [03]   | `postgres` | `structure.allow` | Hazard kinds "in the diff tool's own words", as a committed value       | No                                | Unstated  | None        | SHAPE:217, DESIGN:421 |
|  [04]   | `queue`    | Name, positional  | A name, `'uploads'`                                                     | No: an unnamed request is private | None      | None        | SHAPE:169, 213, 214   |
|  [05]   | `bucket`   | None drawn        | None                                                                    | None                              | None      | None        | SHAPE:174             |
|  [06]   | `cache`    | None drawn        | None                                                                    | None                              | None      | None        | SHAPE:174, DESIGN:347 |
|  [07]   | `stream`   | None drawn        | None                                                                    | None                              | None      | None        | SHAPE:174             |

- A request takes no type argument (SHAPE:215)
- Categories an app asks for whose request builder no sketch draws: embedded database (SQLite), embedded analytics (DuckDB), analytical database (ClickHouse) (DESIGN:225-227), and durable key-value data, "a separate request with backup" (DESIGN:350)
- Outputs of a request reach a process as `ZIRBANA_<KEY>_<PROPERTY>` (SHAPE:405): `postgres` gives `HOST`, `PORT`, `USER`, `PASSWORD`, `DATABASE`, `URL`, `POOL_URL` (SHAPE:409), a queue or a stream `STORE`, `URL`, `NAME` (DESIGN:208), a bucket at least `BUCKET` (SHAPE:405), and a cache "an address, a credential, and a key prefix" (DESIGN:347)

### [02.7]-[CONTAINER_AND_DAEMON]

| [INDEX] | [BUILDER]   | [FIELD]          | [ACCEPTS]                                                                | [REQUIRED]                    | [DEFAULT]                                                   | [REFERS_TO]             | [SOURCE]                   |
| :-----: | :---------- | :--------------- | :----------------------------------------------------------------------- | :---------------------------- | :---------------------------------------------------------- | :---------------------- | :------------------------- |
|  [01]   | `container` | Name, positional | A name                                                                   | Required                      | None                                                        | None                    | SHAPE:234, 256             |
|  [02]   | `container` | `image`          | Text, `'<image>'`                                                        | Unstated, drawn in every form | None                                                        | None                    | SHAPE:234, 256, 353        |
|  [03]   | `container` | `lifetime`       | Lifetime value                                                           | No                            | "Per row of section 11", DESIGN:107                         | None                    | SHAPE:234, 279             |
|  [04]   | `container` | `keep`           | Keep value                                                               | No                            | Boot, always, DESIGN:658                                    | None                    | SHAPE:257, 272             |
|  [05]   | `container` | `volumes`        | Map of a volume name to a path, `{ data: '/data' }`                      | No                            | Unstated                                                    | None                    | SHAPE:353                  |
|  [06]   | `container` | `env`            | Map of a variable name its image reads to a value or an output of a part | No                            | Unstated                                                    | Part output             | SHAPE:277, DESIGN:210      |
|  [07]   | `container` | `on`             | Machine value                                                            | No                            | `on` of its environment, DESIGN:104                         | Machine                 | SHAPE:276, 311             |
|  [08]   | `container` | `command`        | "the same meaning" as a daemon's                                         | No                            | Unstated                                                    | None                    | DESIGN:681                 |
|  [09]   | `daemon`    | Name, positional | A name                                                                   | Required                      | None                                                        | None                    | SHAPE:235, 254             |
|  [10]   | `daemon`    | `command`        | Program and its arguments, an argument list                              | Required, DESIGN:670, 691     | None                                                        | None                    | SHAPE:235, 254, 270        |
|  [11]   | `daemon`    | `binary`         | Present, or `file(...)` that the engine uploads                          | No                            | Present on the host, DESIGN:671                             | None                    | SHAPE:254, 270             |
|  [12]   | `daemon`    | `scope`          | `'user'`, `'system'`                                                     | No                            | `'user'` on `local`, `'system'` on a machine, DESIGN:672    | None                    | DESIGN:672                 |
|  [13]   | `daemon`    | `env`            | A map                                                                    | No                            | A default `PATH` alone, DESIGN:673                          | None                    | DESIGN:673                 |
|  [14]   | `daemon`    | `secrets`        | "references to secrets"                                                  | No                            | None stated beside `env`, DESIGN:673                        | A secret, form unstated | DESIGN:673                 |
|  [15]   | `daemon`    | `cwd`            | A path                                                                   | No                            | The product's folder, DESIGN:674                            | None                    | DESIGN:674                 |
|  [16]   | `daemon`    | `user`           | A name                                                                   | No                            | Invoking user, or root, DESIGN:675                          | None                    | DESIGN:675                 |
|  [17]   | `daemon`    | `limits`         | `{ memory, cpus, files }`                                                | No                            | None, DESIGN:676                                            | None                    | DESIGN:676                 |
|  [18]   | `daemon`    | `after`          | Daemon values                                                            | No                            | None, DESIGN:677                                            | Daemon                  | DESIGN:677                 |
|  [19]   | `daemon`    | `logs`           | `{ max }`, a size                                                        | No                            | 50 MB, DESIGN:678                                           | None                    | DESIGN:678                 |
|  [20]   | `daemon`    | `on`             | Machine value                                                            | No                            | `on` of its environment, DESIGN:679                         | Machine                 | DESIGN:679                 |
|  [21]   | `daemon`    | `keep`           | Keep value                                                               | No                            | Login on `local`, boot on a machine, on failure, DESIGN:655 | None                    | SHAPE:236, 255             |
|  [22]   | `daemon`    | `lifetime`       | None: "A declared daemon takes no `lifetime`"                            | None                          | None                                                        | None                    | SHAPE:282, DESIGN:623      |
|  [23]   | `file`      | Path, positional | `'./bin/exporter'`                                                       | Required                      | None                                                        | None                    | SHAPE:254                  |
|  [24]   | `ssh`       | `host`           | An address, `'<address>'`                                                | Unstated                      | None                                                        | None                    | SHAPE:248                  |
|  [25]   | `ssh`       | `user`           | A user holding passwordless sudo                                         | Unstated                      | None                                                        | None                    | SHAPE:248, 267, DESIGN:522 |

- A daemon declared with `command` alone is complete (DESIGN:691)
- A daemon is declared in an environment only, `local` or a named one, and needs a root, since the backend name marks whose it is (SHAPE:269, DESIGN:620, 622)

### [02.8]-[KEEP_AND_LIFETIME]

| [INDEX] | [BUILDER]   | [FIELD]          | [ACCEPTS]                                                       | [REQUIRED]             | [DEFAULT]                                               | [SOURCE]                   |
| :-----: | :---------- | :--------------- | :-------------------------------------------------------------- | :--------------------- | :------------------------------------------------------ | :------------------------- |
|  [01]   | Keep        | `start`          | `'boot'`, `'login'`, `'manual'`                                 | No                     | Per kept thing, DESIGN:653-662                          | DESIGN:631, SHAPE:236      |
|  [02]   | Keep        | `restart`        | `'never'`, `'on-failure'`, `'always'`                           | No                     | `'always'` for a container, `'on-failure'` for a daemon | DESIGN:632, SHAPE:236, 255 |
|  [03]   | Keep        | `attempts`       | A count, or `'unlimited'`                                       | No                     | `'unlimited'`                                           | DESIGN:633                 |
|  [04]   | Keep        | `ready`          | `{ http }`, `{ tcp }`, `{ exec }`, or `'notify'`, with `within` | No                     | Ready once started                                      | DESIGN:634, SHAPE:255, 257 |
|  [05]   | Keep        | `ready.within`   | A duration, `'30s'`                                             | No                     | Unstated                                                | SHAPE:255, DESIGN:634      |
|  [06]   | Keep        | `stop`           | `{ signal, within }`                                            | No                     | `TERM`, 10 seconds                                      | DESIGN:635                 |
|  [07]   | `expiring`  | Time, positional | A duration, `'2d'`                                              | Unstated               | None                                                    | SHAPE:234, 279, 386        |
|  [08]   | `expiring`  | `renew`          | `'activity'`                                                    | No, SHAPE:386 omits it | Unstated                                                | SHAPE:234, 279, 280        |
|  [09]   | `ephemeral` | None             | None                                                            | None                   | None                                                    | SHAPE:279                  |
|  [10]   | `stable`    | None             | None                                                            | None                   | None                                                    | SHAPE:279                  |

Default `start` and `restart` per kept thing (DESIGN:653-662):

| [INDEX] | [KEPT_THING]                              | [START]                             | [RESTART]  | [SOURCE]   |
| :-----: | :---------------------------------------- | :---------------------------------- | :--------- | :--------- |
|  [01]   | Declared daemon                           | Login on `local`, boot on a machine | On failure | DESIGN:655 |
|  [02]   | Docker on a Mac                           | By the engine, on first use         | On failure | DESIGN:656 |
|  [03]   | Docker Engine on Linux                    | Boot                                | Always     | DESIGN:657 |
|  [04]   | Declared container                        | Boot                                | Always     | DESIGN:658 |
|  [05]   | Part instance, self-hosted in a container | Boot                                | Always     | DESIGN:659 |
|  [06]   | App process                               | Boot                                | Always     | DESIGN:660 |
|  [07]   | Worker process                            | Boot                                | Always     | DESIGN:661 |
|  [08]   | Sandbox, development part, fixture        | Manual                              | Never      | DESIGN:662 |

- `keep` is a field of a daemon, a container, and an app process, and of a self-hosted container form of a part (SHAPE:272, DESIGN:106, 627)
- A sandbox is expiring unless its maker states another lifetime (SHAPE:389), and a fixture and a development part are ephemeral (DESIGN:966, 967)

### [02.9]-[VENDOR_VALUES]

| [INDEX] | [BUILDER]           | [FIELD]            | [ACCEPTS]                                                               | [REQUIRED] | [DEFAULT] | [SOURCE]           |
| :-----: | :------------------ | :----------------- | :---------------------------------------------------------------------- | :--------- | :-------- | :----------------- |
|  [01]   | `hetzner.server`    | `size`             | A plan: "a known name that completes, or any string its vendor accepts" | Unstated   | Unstated  | SHAPE:49, 85, 102  |
|  [02]   | `hetzner.server`    | `region`           | A region, read as `size` is                                             | Unstated   | Unstated  | SHAPE:49, 85, 102  |
|  [03]   | `cloudflare.zone`   | Domain, positional | `'<domain>'`                                                            | Required   | None      | SHAPE:86           |
|  [04]   | `cloudflare.r2`     | None drawn         | None                                                                    | None       | None      | SHAPE:121          |
|  [05]   | `github.repository` | `visibility`       | `'public'`                                                              | Unstated   | Unstated  | SHAPE:90           |
|  [06]   | `github.repository` | `merge`            | `'squash'`                                                              | Unstated   | Unstated  | SHAPE:90           |
|  [07]   | `tailscale.tailnet` | None drawn         | None                                                                    | None       | None      | SHAPE:92           |
|  [08]   | `doppler.project`   | Name, positional   | `'<name>'`, `'tools'`                                                   | Required   | None      | SHAPE:93, 251      |
|  [09]   | `backblaze.b2`      | Bucket, positional | `'<bucket>'`                                                            | Required   | None      | SHAPE:94, 123, 251 |

- A vendor's credential sits under its provider's own variable name in the secret store, and no field of `account` repeats it (SHAPE:108, DESIGN:1231)
- A hosted form takes the options of its vendor's service this product integrates, and no raw provider setting passes through (DESIGN:198)

### [02.10]-[TEST_ACT_AND_COMPOSED]

| [INDEX] | [BUILDER] | [FIELD]                   | [ACCEPTS]                                     | [REQUIRED] | [DEFAULT]                                | [REFERS_TO] | [SOURCE]                        |
| :-----: | :-------- | :------------------------ | :-------------------------------------------- | :--------- | :--------------------------------------- | :---------- | :------------------------------ |
|  [01]   | `fixture` | Part, positional          | A part value, or a declared part value by key | Required   | None                                     | None        | SHAPE:527, 536, 542, DESIGN:108 |
|  [02]   | `fixture` | `instance`                | `'shared'`, `'own'`                           | No         | `'shared'`, DESIGN:109                   | None        | SHAPE:537, 545, DESIGN:1026     |
|  [03]   | `sandbox` | Part or image, positional | A part value, or an image                     | Required   | None                                     | None        | SHAPE:376, 386, DESIGN:108, 977 |
|  [04]   | `sandbox` | `lifetime`                | Lifetime value                                | No         | Expiring, SHAPE:389, DESIGN:981          | None        | SHAPE:386                       |
|  [05]   | `sandbox` | `on`                      | A machine                                     | No         | This computer, SHAPE:390, DESIGN:979     | Machine     | DESIGN:1070                     |
|  [06]   | `part`    | Name, positional          | A name                                        | Required   | None                                     | None        | SHAPE:352                       |
|  [07]   | `part`    | `container`               | Container value                               | Unstated   | None, each member states one, DESIGN:111 | Container   | SHAPE:353                       |
|  [08]   | `part`    | `share`                   | `'index'`                                     | Unstated   | Unstated                                 | None        | SHAPE:354                       |

- A composed part "states its outputs as named output kinds, as data" (SHAPE:359), and no field for them is drawn

### [02.11]-[WORKER]

These fields belong to the worker library and reach no document (SHAPE:464, 516).

| [INDEX] | [BUILDER]  | [FIELD]       | [ACCEPTS]                                                                                              | [DEFAULT] | [SOURCE]           |
| :-----: | :--------- | :------------ | :----------------------------------------------------------------------------------------------------- | :-------- | :----------------- |
|  [01]   | `worker`   | `source`      | A queue, a stream, or a schedule                                                                       | None      | SHAPE:456, 477-483 |
|  [02]   | `worker`   | `handle`      | A function given work and a context of its id and attempt                                              | None      | SHAPE:457          |
|  [03]   | `worker`   | `concurrency` | A count, `4`                                                                                           | Unstated  | SHAPE:436, 458     |
|  [04]   | `worker`   | `timeout`     | A duration, `'2m'`                                                                                     | Unstated  | SHAPE:432, 459     |
|  [05]   | `worker`   | `retry`       | `{ attempts, backoff, cap, dead }`, `{ attempts: 5, backoff: 'exponential', cap: '5m', dead: 'keep' }` | Unstated  | SHAPE:433, 460     |
|  [06]   | `worker`   | Hooks         | Functions called around each piece of work                                                             | Unstated  | SHAPE:461          |
|  [07]   | `queue`    | `retention`   | A duration, `'7d'`                                                                                     | Unstated  | SHAPE:428, 469     |
|  [08]   | `queue`    | By hand       | `{ store, url, name }`, `store: 'postgres'`                                                            | None      | SHAPE:465, 466     |
|  [09]   | `stream`   | `from`        | `'start'`, `'end'`                                                                                     | Unstated  | SHAPE:434, 491     |
|  [10]   | `schedule` | `into`        | A queue that belongs to its worker alone                                                               | None      | SHAPE:435, 487     |
|  [11]   | `send`     | `key`         | A dedup key, `'<id>'`                                                                                  | Unstated  | SHAPE:449, 469     |
|  [12]   | `send`     | `delay`       | A duration, `'10s'`                                                                                    | Unstated  | SHAPE:449, 469     |

## [03]-[CLOSED_SETS]

| [INDEX] | [SET]                               | [MEMBERS]                                                                                                                                                                               | [SOURCE]                                  |
| :-----: | :---------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------- |
|  [01]   | `hosting`                           | `'self'`, `'vendor'`                                                                                                                                                                    | SHAPE:132                                 |
|  [02]   | `scheduling`                        | `'machine'`, `'cluster'`                                                                                                                                                                | SHAPE:133, DESIGN:532, 533, 1183          |
|  [03]   | `keep.start`                        | `'boot'`, `'login'`, `'manual'`                                                                                                                                                         | DESIGN:631                                |
|  [04]   | `keep.restart`                      | `'never'`, `'on-failure'`, `'always'`                                                                                                                                                   | DESIGN:632                                |
|  [05]   | `keep.attempts`                     | A count, or `'unlimited'`                                                                                                                                                               | DESIGN:633                                |
|  [06]   | `keep.ready`                        | `{ http }`, `{ tcp }`, `{ exec }`, `'notify'`                                                                                                                                           | DESIGN:634                                |
|  [07]   | `keep.stop.signal`                  | `TERM` as default, and no set stated                                                                                                                                                    | DESIGN:635                                |
|  [08]   | Daemon `scope`                      | `'user'`, `'system'`                                                                                                                                                                    | DESIGN:672                                |
|  [09]   | Lifetimes                           | `ephemeral()`, `expiring(time, { renew })`, `stable()`                                                                                                                                  | SHAPE:279, DESIGN:952-955, BRIEF:104, 214 |
|  [10]   | `renew`                             | `'activity'`, the one member named                                                                                                                                                      | SHAPE:280, DESIGN:992                     |
|  [11]   | Fixture `instance`                  | `'shared'`, `'own'`                                                                                                                                                                     | DESIGN:109                                |
|  [12]   | Bases                               | `node`, `python`, `dotnet`, `rust`, `files`                                                                                                                                             | SHAPE:64                                  |
|  [13]   | Source values                       | `node`, `python`, `dotnet`, `rust`, `files`, `image`                                                                                                                                    | DESIGN:734-742                            |
|  [14]   | Accessor languages, from a base     | `node`, `python`, `dotnet`, `rust`                                                                                                                                                      | SHAPE:411, 412                            |
|  [15]   | `local.docker.start`                | `'login'`, the one member shown                                                                                                                                                         | SHAPE:233, 265, DESIGN:649                |
|  [16]   | Words that select a form            | `machine`, `cluster`, or a vendor's name                                                                                                                                                | DESIGN:262                                |
|  [17]   | Categories                          | Relational database, embedded database, embedded analytics, analytical database, object storage, cache, queue, stream, reverse proxy and TLS, identity, telemetry, backup, secrets, DNS | DESIGN:222-237                            |
|  [18]   | Members                             | PostgreSQL, SQLite, DuckDB, ClickHouse, SeaweedFS, RustFS, Garage, Valkey, Traefik, nginx, Victoria                                                                                     | DESIGN:224-234                            |
|  [19]   | Properties of a relational database | `HOST`, `PORT`, `USER`, `PASSWORD`, `DATABASE`, `URL`, `POOL_URL`                                                                                                                       | SHAPE:409, DESIGN:208                     |
|  [20]   | Properties of a queue or a stream   | `STORE`, `URL`, `NAME`                                                                                                                                                                  | DESIGN:208, SHAPE:465                     |
|  [21]   | Extensions on PostgreSQL 19         | Confirmed: pgvector, PostGIS, pg_cron, pg_partman. Refused: TimescaleDB, ParadeDB `pg_search`                                                                                           | DESIGN:395, 396                           |
|  [22]   | `structure.allow`                   | Hazard kinds "in the diff tool's own words", not listed                                                                                                                                 | SHAPE:217, DESIGN:421                     |
|  [23]   | `github.repository` values          | `visibility: 'public'`, `merge: 'squash'`, the ones shown                                                                                                                               | SHAPE:90                                  |
|  [24]   | Stream `from`                       | `'start'`, `'end'`                                                                                                                                                                      | SHAPE:491                                 |
|  [25]   | `retry.backoff`                     | `'exponential'`, the one shown                                                                                                                                                          | SHAPE:433                                 |
|  [26]   | `retry.dead`                        | `'keep'`, the one shown                                                                                                                                                                 | SHAPE:433                                 |
|  [27]   | Queue `store`                       | `'postgres'` shown, and "its member's word"                                                                                                                                             | SHAPE:465, 466, DESIGN:360                |
|  [28]   | Acts                                | `plan`, `apply`, `up`, `emit`, `generate`, `connect`, `logs`, `exec`, `sandbox`                                                                                                         | SHAPE:366-376                             |
|  [29]   | Supervisors a refusal names         | launchd, systemd, Docker's daemon, workload controllers                                                                                                                                 | DESIGN:595-601, 637, STANDARD:36          |
|  [30]   | Kinds                               | Account, machine, environment, part, app, container, daemon, operation, fixture, worker, vendor                                                                                         | DESIGN:64-76, BRIEF:75-87                 |

- A closed choice is a closed set of words, one name per concept on every surface (SHAPE:52)
- `machine` is both a kind and a value of `scheduling`, and `store` is both an account's store of state and the member word of a queue (SHAPE:66)
- A field, a default, or a closed set of words cannot differ between languages, since every builder is generated from one set of types (SHAPE:596)

## [04]-[IDENTITIES]

| [INDEX] | [IDENTITY]                             | [FORMED_AS]                                                                                  | [SOURCE]                                  |
| :-----: | :------------------------------------- | :------------------------------------------------------------------------------------------- | :---------------------------------------- |
|  [01]   | Backend, `"backend": "<name>"`         | The backend's name, unqualified                                                              | SHAPE:581, document.rs:51                 |
|  [02]   | `machine:web`                          | `machine:` and the machine's name                                                            | SHAPE:582                                 |
|  [03]   | `app:portfolio`                        | `app:` and the app's name                                                                    | SHAPE:583                                 |
|  [04]   | `environment:production`               | `environment:` and the environment's name                                                    | SHAPE:585                                 |
|  [05]   | `portfolio.db`                         | `<app>.<key>` of an unnamed request                                                          | SHAPE:213, 584, DESIGN:156                |
|  [06]   | Named request, `queue('uploads')`      | "belongs to the backend", and its id form is not drawn                                       | SHAPE:214                                 |
|  [07]   | A reference inside a document          | The referred id as text, `"machines": ["machine:web"]`                                       | SHAPE:585                                 |
|  [08]   | A form value in a document             | An object tagged `"vendor": "hetzner"`, with the builder's fields                            | SHAPE:582                                 |
|  [09]   | A request in a document                | An object tagged `"part": "postgres"`, with its `id` and options                             | SHAPE:584                                 |
|  [10]   | A source in a document                 | An object tagged `"base": "node"`, with `"folder"`                                           | SHAPE:583                                 |
|  [11]   | A process, in code                     | `portfolio.processes.work`, and its document form is not drawn                               | SHAPE:291, 293                            |
|  [12]   | Daemon                                 | `zirbana.<backend>.<environment>.<name>`, as launchd label and unit name                     | DESIGN:701, BRIEF:286                     |
|  [13]   | Connection value variable              | `ZIRBANA_<KEY>_<PROPERTY>`, key in upper case with an underscore at each word boundary       | SHAPE:405, 407, DESIGN:202                |
|  [14]   | Setting variable                       | `ZIRBANA_<SETTING>`, `logLevel` as `LOG_LEVEL`                                               | SHAPE:406, 407, DESIGN:203                |
|  [15]   | Owned machine's SSH key                | In the account's secret store by machine name                                                | SHAPE:266, DESIGN:150                     |
|  [16]   | Vendor credential                      | Its provider's own variable name, `HCLOUD_TOKEN`                                             | SHAPE:108, DESIGN:1075                    |
|  [17]   | Fixture by key                         | `fixtures.<key>` of an app's accessor, holding the declared part value                       | SHAPE:416, 536, DESIGN:1214               |
|  [18]   | Accessor file                          | `apps/<app>/zirbana.gen.<ext>`                                                               | SHAPE:412                                 |
|  [19]   | Instance, `instance(postgres, 'main')` | Its writer's name, and its id form is not drawn                                              | SHAPE:124, 138                            |
|  [20]   | Stream worker                          | Its name is its consumer group, on the run plane                                             | SHAPE:490, DESIGN:1229                    |
|  [21]   | A name a writer chooses                | A lowercase letter, then lowercase letters, digits, and inner hyphens, 63 characters at most | SHAPE:105, DESIGN:1249, document.rs:54-59 |

- A name becomes a host name, a unit name, and a label (SHAPE:105, document.rs:29)
- One `Name` type serves every kind in the code, and a machine name passes where an app name is wanted, and ids branded by kind are open for phase [03] (STANDARD:175)
- Container, daemon, zone, route, and place rows have no document id drawn (SHAPE:578-586)

## [05]-[REFUSALS]

### [05.1]-[AT_CHECK]

Rules the specs place at check, which reads the document alone (SHAPE:643).

| [INDEX] | [RULE]                                         | [SUBJECTS]                                  | [SOURCE]                                  |
| :-----: | :--------------------------------------------- | :------------------------------------------ | :---------------------------------------- |
|  [01]   | A name breaks the name rule                    | Every name a writer chooses                 | SHAPE:105, DESIGN:1249, document.rs:54-59 |
|  [02]   | `schema` is not the engine's own release       | `schema`                                    | SHAPE:598, DESIGN:1250, document.rs:38-41 |
|  [03]   | One name declared twice with different options | A named request and its options             | SHAPE:215                                 |
|  [04]   | Two names yield one variable                   | `needs` keys and `settings` keys of one app | SHAPE:345, DESIGN:205                     |
|  [05]   | A field the shape does not hold, in code alone | Every field of `Document`                   | document.rs:46, STANDARD:176              |

- A refused document names the path of the field at fault (SHAPE:599)

### [05.2]-[AT_PLANNING]

Rules the specs place at planning or resolving, which read the catalog, a vendor, or the choices of an environment.

| [INDEX] | [RULE]                                                                | [SUBJECTS]                                | [SOURCE]                             |
| :-----: | :-------------------------------------------------------------------- | :---------------------------------------- | :----------------------------------- |
|  [01]   | A plan or a region its vendor rejects                                 | Fields of a vendor value                  | SHAPE:58                             |
|  [02]   | `hosting: 'vendor'` with two vendors that offer one category          | `hosting`, the vendors of the backend     | SHAPE:157                            |
|  [03]   | `hosting: 'vendor'` with no vendor that offers a category             | `hosting`, the vendors of the backend     | SHAPE:158, DESIGN:191                |
|  [04]   | Several machines under `'machine'` with no `on`                       | `machines`, `on`, `scheduling`            | SHAPE:310, DESIGN:146                |
|  [05]   | Parts or processes on two machines with no private network            | `account.network`, `on`, `place`          | SHAPE:314, DESIGN:526                |
|  [06]   | A stateful instance whose machine or form changes with no move stated | `on` of an instance, `forms`, `hosting`   | SHAPE:318, DESIGN:1059               |
|  [07]   | An option the chosen form lacks                                       | Member options, the resolved form         | SHAPE:597, 646, DESIGN:196, BRIEF:96 |
|  [08]   | A secret with no value in the secret store                            | `secret()`                                | SHAPE:342, DESIGN:203                |
|  [09]   | `scheduling: 'cluster'` before the cluster step                       | `scheduling`                              | DESIGN:583, ARCH:569, BRIEF:276      |
|  [10]   | A `keep` value its supervisor cannot honor                            | Every field of `keep`, and the supervisor | DESIGN:637                           |
|  [11]   | A feature one guest system lacks                                      | A container                               | DESIGN:498                           |
|  [12]   | The catalog's major moved past an instance's: the plan stops by name  | `major`                                   | DESIGN:450, 1215                     |
|  [13]   | An extension not installable on 19                                    | `extensions`                              | DESIGN:396                           |
|  [14]   | No `backup` target: the plan warns, and refuses nothing               | `backup`                                  | SHAPE:137, DESIGN:428                |

### [05.3]-[UNDER_ONE_SCHEDULING_OR_SUPERVISOR]

Rules that hold under one value of `scheduling`, one supervisor, or one kind of form. `DESIGN.md` places every refusal of `keep` by a supervisor at planning (DESIGN:637).

| [INDEX] | [UNDER]                 | [RULE]                                               | [SUBJECTS]                         | [SOURCE]                    |
| :-----: | :---------------------- | :--------------------------------------------------- | :--------------------------------- | :-------------------------- |
|  [01]   | `'cluster'`             | An environment's `on` is refused                     | `on`                               | SHAPE:315, DESIGN:570, 1193 |
|  [02]   | `'cluster'`             | An even count of servers is refused                  | `servers`                          | SHAPE:317, DESIGN:556, 1192 |
|  [03]   | `'cluster'`             | `ephemeral` and `expiring` are refused               | `lifetime`                         | SHAPE:281, DESIGN:580, 974  |
|  [04]   | `'cluster'`             | A `keep` value a workload controller cannot honor    | `keep` of a container, app process | SHAPE:274, DESIGN:579       |
|  [05]   | `'cluster'`             | `start: 'login'`                                     | `keep.start`                       | DESIGN:631                  |
|  [06]   | `'cluster'`             | `restart: 'never'` and `'on-failure'`                | `keep.restart`                     | DESIGN:632, 1195            |
|  [07]   | `'cluster'`             | `attempts` as a count                                | `keep.attempts`                    | DESIGN:633, 1195            |
|  [08]   | `'cluster'`             | A stop signal, unless the image states it            | `keep.stop.signal`                 | DESIGN:635, 1195            |
|  [09]   | `'machine'`             | Replicas of a routed process on two machines         | `replicas`, `port`, `place`        | SHAPE:313, DESIGN:544, 1197 |
|  [10]   | launchd, a Mac          | `start: 'boot'` under user scope                     | `keep.start`, `scope`              | DESIGN:631                  |
|  [11]   | launchd, a Mac          | `attempts` as a count                                | `keep.attempts`                    | DESIGN:633                  |
|  [12]   | launchd, a Mac          | A stop signal other than `TERM`                      | `keep.stop.signal`                 | DESIGN:635                  |
|  [13]   | launchd, a Mac          | `limits.memory` and `limits.cpus`                    | `limits`                           | DESIGN:676                  |
|  [14]   | launchd, a Mac          | `after`                                              | `after`                            | DESIGN:677                  |
|  [15]   | Off systemd             | `ready: 'notify'`                                    | `keep.ready`                       | DESIGN:634                  |
|  [16]   | Docker, a container     | `start: 'login'`                                     | `keep.start`                       | DESIGN:631                  |
|  [17]   | Docker, a container     | `start: 'boot'` with `restart` other than `'always'` | `keep.start`, `keep.restart`       | DESIGN:631, 1205            |
|  [18]   | Docker, a container     | `attempts` as a count with `restart: 'always'`       | `keep.attempts`, `keep.restart`    | DESIGN:633                  |
|  [19]   | User scope              | `user`                                               | `user`, `scope`                    | DESIGN:675                  |
|  [20]   | Hosted or embedded form | `keep`                                               | `keep` of a part                   | SHAPE:273, DESIGN:627       |

### [05.4]-[ACROSS_FIELDS]

Rules whose subjects are two or more fields, at any stage. `STANDARD.md` states that such rules need a pass after decode and an error enum of `types` (STANDARD:177).

| [INDEX] | [RULE]                                                                      | [FIELDS]                                          | [STAGE_STATED]       | [SOURCE]                    |
| :-----: | :-------------------------------------------------------------------------- | :------------------------------------------------ | :------------------- | :-------------------------- |
|  [01]   | An ephemeral lifetime with `restart` other than `'never'` is refused        | `lifetime`, `keep.restart`                        | Unstated             | SHAPE:281, DESIGN:647       |
|  [02]   | `start: 'boot'` on a container needs `restart: 'always'`                    | `keep.start`, `keep.restart`                      | Planning, DESIGN:637 | DESIGN:631, 1205            |
|  [03]   | A count of `attempts` with `'always'` on a container is refused             | `keep.attempts`, `keep.restart`                   | Planning, DESIGN:637 | DESIGN:633                  |
|  [04]   | `start: 'boot'` under user scope on a Mac is refused                        | `keep.start`, `scope`                             | Planning, DESIGN:637 | DESIGN:631                  |
|  [05]   | `user` under user scope is refused                                          | `user`, `scope`                                   | Unstated             | DESIGN:675                  |
|  [06]   | An environment's `on` under `'cluster'` is refused                          | `on`, `scheduling`                                | Unstated             | SHAPE:315                   |
|  [07]   | Several machines under `'machine'` need `on`                                | `machines`, `on`, `scheduling`                    | Planning             | SHAPE:309, 310              |
|  [08]   | An even count of `servers` is refused                                       | `servers`, `scheduling`                           | Unstated             | SHAPE:317                   |
|  [09]   | `ephemeral` and `expiring` under `'cluster'` are refused                    | `lifetime`, `scheduling`                          | Unstated             | SHAPE:281, DESIGN:974       |
|  [10]   | Replicas of a routed process on two machines under `'machine'` are refused  | `replicas`, `port`, routes, `place`, `scheduling` | Unstated             | SHAPE:313                   |
|  [11]   | Placement across machines needs a private network                           | `account.network`, `on`, `place`                  | Planning             | SHAPE:314                   |
|  [12]   | A secret named in a source's `env` is refused                               | `env` of a source, `settings` of that app         | Unstated             | SHAPE:207, DESIGN:751       |
|  [13]   | A `needs` key and a `settings` key that yield one variable                  | `needs`, `settings`                               | Check                | SHAPE:345                   |
|  [14]   | One name declared twice with different options                              | A named request in two apps                       | Check                | SHAPE:215                   |
|  [15]   | A major upgrade with no `backup` is refused                                 | `major`, `backup`                                 | Unstated             | SHAPE:160, DESIGN:451, 1216 |
|  [16]   | `hosting: 'vendor'` needs exactly one vendor per category                   | `hosting`, `forms`, vendor values of the backend  | Planning             | SHAPE:157, 158              |
|  [17]   | `keep` on a hosted or embedded form is refused                              | `keep`, the resolved form                         | Unstated             | SHAPE:273                   |
|  [18]   | A stateful instance's changed machine or form needs a stated move           | `on`, `forms`, `hosting`, stored state            | Planning             | SHAPE:318                   |
|  [19]   | Only a second instance of one member states `serves`, with no refusal named | `serves`, `instances`                             | None                 | SHAPE:150, DESIGN:154       |
|  [20]   | Any environment with machines needs `store`, with no refusal named          | `account.store`, `machines`                       | None                 | SHAPE:109, DESIGN:1078      |
|  [21]   | Under `'cluster'` an account states `registry`, with no refusal named       | `account.registry`, `scheduling`                  | None                 | SHAPE:111, DESIGN:885       |
|  [22]   | A machine is in one environment, with no refusal named                      | `machines` of every environment                   | None                 | SHAPE:152, DESIGN:149       |
|  [23]   | `set` names settings of that app, with no refusal named                     | `set`, `settings` of an app                       | None                 | SHAPE:336, 341              |

### [05.5]-[STAGE_UNSTATED]

Refusals no line places at a stage, and what each one's subjects need.

| [INDEX] | [RULE]                                                                             | [SUBJECTS_ARE]                                    | [SOURCE]              |
| :-----: | :--------------------------------------------------------------------------------- | :------------------------------------------------ | :-------------------- |
|  [01]   | A secret in a build's `env`                                                        | All in the document                               | SHAPE:207, DESIGN:751 |
|  [02]   | An ephemeral lifetime with `restart` other than `'never'`                          | All in the document once defaults apply           | SHAPE:281, DESIGN:647 |
|  [03]   | `on` of an environment under `'cluster'`                                           | All in the document                               | SHAPE:315, DESIGN:570 |
|  [04]   | An even count of servers                                                           | All in the document                               | SHAPE:317, DESIGN:556 |
|  [05]   | `ephemeral` and `expiring` under `'cluster'`                                       | All in the document                               | SHAPE:281, DESIGN:974 |
|  [06]   | Replicas of a routed process on two machines under `'machine'`                     | In the document, once derived routes are known    | SHAPE:313, DESIGN:544 |
|  [07]   | `user` under user scope                                                            | In the document, once the default `scope` applies | DESIGN:675            |
|  [08]   | `keep` on a hosted or embedded form                                                | The resolved form                                 | SHAPE:273, DESIGN:627 |
|  [09]   | A major upgrade with no `backup`                                                   | `major` against the instance's stored major       | SHAPE:160, DESIGN:451 |
|  [10]   | A large-file-storage path, or an unreachable or dirty submodule, in an app's paths | The snapshot of the working tree                  | DESIGN:777, 778       |
|  [11]   | An instance with btree_gist indexes on `inet` or `cidr`, before an upgrade         | The live database, "before it stops anything"     | DESIGN:432            |
|  [12]   | A stale accessor file or workflow file fails the plan run of delivery              | Files in the repository                           | SHAPE:413, 782        |

### [05.6]-[RUN_PLANE]

Refusals of the worker library, which reads no document.

| [INDEX] | [RULE]                                       | [SUBJECTS]                      | [SOURCE]              |
| :-----: | :------------------------------------------- | :------------------------------ | :-------------------- |
|  [01]   | A second worker on one queue in one program  | `source`                        | SHAPE:486, DESIGN:926 |
|  [02]   | `concurrency` above one on a `stream` source | `concurrency`, `source`         | SHAPE:492, DESIGN:928 |
|  [03]   | An option a member cannot honor              | Options of a source, the member | SHAPE:495, DESIGN:932 |

- A refusal is one variant naming its subject (part, option, form, field, supervisor), built where the rule is tested (STANDARD:36)

## [06]-[TEXT_FORMATS]

Values written as text with a unit or a format, and what the specs state of each format.

| [INDEX] | [VALUE]                                        | [FIELD]                                       | [FORMAT_STATED]                                                                   | [SOURCE]                              |
| :-----: | :--------------------------------------------- | :-------------------------------------------- | :-------------------------------------------------------------------------------- | :------------------------------------ |
|  [01]   | `'2d'`                                         | Time of `expiring`                            | Unstated                                                                          | SHAPE:234, 386                        |
|  [02]   | `'30s'`                                        | `keep.ready.within`                           | Unstated                                                                          | SHAPE:255                             |
|  [03]   | 10 seconds, in prose                           | Default of `keep.stop.within`                 | Unstated as written text                                                          | DESIGN:635                            |
|  [04]   | `'2m'`, `'5m'`, `'7d'`, `'10s'`                | Worker `timeout`, `cap`, `retention`, `delay` | Unstated                                                                          | SHAPE:428, 432, 433, 449              |
|  [05]   | `'8GiB'`                                       | `local.docker.memory`                         | Unstated, an IEC suffix shown                                                     | SHAPE:233                             |
|  [06]   | 50 MB, in prose                                | Default of daemon `logs.max`                  | "a size", and an SI suffix in prose                                               | DESIGN:678                            |
|  [07]   | `limits.memory`, `limits.cpus`, `limits.files` | Daemon limits                                 | Unstated                                                                          | DESIGN:676                            |
|  [08]   | `4`                                            | `local.docker.cpus`                           | A whole number shown, and a fraction unstated                                     | SHAPE:233                             |
|  [09]   | `':9100/metrics'`                              | `keep.ready.http` of a daemon                 | Unstated: a port and a path                                                       | SHAPE:255                             |
|  [10]   | `'/health'`                                    | `keep.ready.http` of a container              | Unstated: a path alone                                                            | SHAPE:257, 353                        |
|  [11]   | `{ tcp }`, `{ exec }`                          | `keep.ready`                                  | Unstated                                                                          | DESIGN:634                            |
|  [12]   | `TERM`                                         | `keep.stop.signal`                            | A signal name with no `SIG` prefix in prose, and written form unstated            | DESIGN:635                            |
|  [13]   | `'0 3 * * *'`                                  | `schedule` cron                               | "A cron expression", read in UTC, five fields shown                               | SHAPE:435, 483, 488                   |
|  [14]   | `'<registry>/legacy@sha256:<digest>'`          | `image(reference)`                            | "names an image by digest"                                                        | SHAPE:194, 211, DESIGN:742            |
|  [15]   | `'<image>'`                                    | `image` of a container                        | Unstated: by digest or by tag                                                     | SHAPE:234, 256, 353                   |
|  [16]   | `'./apps/portfolio'`                           | Folder of a source                            | "read from the repository's root, where the definition sits"                      | SHAPE:171, 198                        |
|  [17]   | `'./apps/api/Api.csproj'`                      | Project of `dotnet`                           | A project file                                                                    | SHAPE:190, DESIGN:738                 |
|  [18]   | `'dist'`                                       | Folder of `files` with `from`                 | "the named output folder of a base's build", and its base folder unstated         | SHAPE:193, 210                        |
|  [19]   | `'./sql'`                                      | `structure`                                   | "a folder of SQL in that app's folder"                                            | SHAPE:173, 216, 735                   |
|  [20]   | `'dist/server.js'`                             | `entry`                                       | "a file of app code inside the built app"                                         | SHAPE:178, 218                        |
|  [21]   | `['.cache']`                                   | `cache`                                       | Folders, and their base folder unstated                                           | SHAPE:188, 205                        |
|  [22]   | `'./bin/exporter'`                             | `file(path)`                                  | Unstated base folder                                                              | SHAPE:254                             |
|  [23]   | `'/opt/sync/sync'`, `'exporter'`               | First word of daemon `command`                | Resolved to an absolute path at planning                                          | SHAPE:235, 254, DESIGN:670            |
|  [24]   | `'/data'`                                      | A path of container `volumes`                 | Unstated                                                                          | SHAPE:353                             |
|  [25]   | A path                                         | Daemon `cwd`                                  | Unstated                                                                          | DESIGN:674                            |
|  [26]   | `'<address>'`                                  | `ssh` `host`                                  | Unstated: an IP address or a host name                                            | SHAPE:248                             |
|  [27]   | `'<domain>'`                                   | `cloudflare.zone`                             | Unstated                                                                          | SHAPE:86                              |
|  [28]   | `'<plan>'`, `'<region>'`                       | `hetzner.server`                              | "a known name that completes, or any string its vendor accepts"                   | SHAPE:49, 85, 102                     |
|  [29]   | `'search'`                                     | `route` `host`                                | Unstated: a label or a whole host name                                            | SHAPE:294                             |
|  [30]   | A path                                         | `route` `path`                                | Unstated                                                                          | SHAPE:319                             |
|  [31]   | `'info'`, `'warn'`, `'<url>'`                  | Setting values                                | "a plain value", and its type unstated                                            | SHAPE:176, 206, 336, 340              |
|  [32]   | `logLevel`                                     | A key of `needs` or `settings`                | Written in upper case with an underscore at each word boundary as a variable      | SHAPE:176, 407                        |
|  [33]   | `API_URL`                                      | A variable of a source's `env`                | Unstated                                                                          | SHAPE:188                             |
|  [34]   | `['vector']`                                   | `extensions`                                  | Names, and whether package or extension names unstated                            | SHAPE:173, DESIGN:392, 395            |
|  [35]   | `'<version>'`                                  | `schema`                                      | The release that printed the document, the engine's package version in code       | SHAPE:580, DESIGN:1250, document.rs:9 |
|  [36]   | A name                                         | Every name a writer chooses                   | A lowercase letter, then lowercase letters, digits, and inner hyphens, 63 at most | SHAPE:105, document.rs:54-59          |

- `STANDARD.md` names `jiff`, `croner`, and `bytesize` as the owners of time, durations, cron, and sizes (STANDARD:60), and `heck` as the owner of variable names from keys (STANDARD:63)
- Numbers drawn as numbers: `port: 3000`, `replicas: 2`, `major: 19`, `cpus: 4`, `concurrency: 4`, `attempts: 5` (SHAPE:178, 179, 124, 233, 436, 433)

## [07]-[GAPS]

What the specs leave unstated that a type must decide.

| [INDEX] | [GAP]                                                                                                                                                              | [TOUCHED_AT]                                                   |
| :-----: | :----------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------- |
|  [01]   | The id form of a named request, an instance, a container, a daemon, a zone, a route, and a place row in a document                                                 | SHAPE:124, 214, 234, 254, 293, 582-585, STANDARD:175           |
|  [02]   | How a process reference (`portfolio.processes.work`) prints in a document                                                                                          | SHAPE:291, 293, 312                                            |
|  [03]   | How a member passed uncalled (`instance(postgres, ...)`) prints, beside a member called (`rustfs()`)                                                               | SHAPE:51, 122, 124                                             |
|  [04]   | The module of `python`, `dotnet`, `rust`, `files`, `image`, `ephemeral`, `stable`, `instance`, `place`, `route`, `set`, `part`, `sandbox`, and each member builder | SHAPE:122, 124, 167, 189-194, 229, 279, 291-293, 336, 352, 386 |
|  [05]   | Request builders of SQLite, DuckDB, ClickHouse, and durable key-value data                                                                                         | DESIGN:225-227, 350                                            |
|  [06]   | Options of `bucket`, `cache`, `stream`, and `queue` requests                                                                                                       | SHAPE:174, DESIGN:258                                          |
|  [07]   | Which requests take a name, and where a name sits when a request takes options                                                                                     | SHAPE:169, 214                                                 |
|  [08]   | Options a member takes under `members`, and the values of a "tuned" instance                                                                                       | SHAPE:138, 159, DESIGN:260                                     |
|  [09]   | Where `keep` of a self-hosted part is written: on `instance`, on a member value, or elsewhere                                                                      | SHAPE:272, DESIGN:106, 659                                     |
|  [10]   | Whether `instance` takes `lifetime`, where lifetime "sits on an instance"                                                                                          | DESIGN:957, 963, 1161, SHAPE:124                               |
|  [11]   | Fields `local` takes beyond `docker`, `containers`, and `daemons`, where `local` "is an environment"                                                               | SHAPE:232, 262, DESIGN:93, 547                                 |
|  [12]   | Fields of `docker` of `local` for mounts and ports, the default size, and the words `start` takes beyond `'login'`                                                 | SHAPE:233, DESIGN:481, 490, 649                                |
|  [13]   | Whether a writer can name an environment `local`                                                                                                                   | SHAPE:62, 262, DESIGN:701                                      |
|  [14]   | Default lifetime of a declared container: DESIGN:107 points to section 11, whose table has no declared-container row                                               | DESIGN:107, 959-967, SHAPE:279                                 |
|  [15]   | Default `restart` of an ephemeral declared container, given rule [01] of section 05.4                                                                              | SHAPE:281, DESIGN:632, 658, 662                                |
|  [16]   | Docker's reading of `start: 'manual'`, which the keep table gives for launchd and systemd alone                                                                    | DESIGN:631, 662                                                |
|  [17]   | Full field list of a container: `image`, `lifetime`, `keep`, `volumes`, `env`, `on`, `command` appear in separate places                                           | SHAPE:234, 256, 276, 277, 353, DESIGN:681                      |
|  [18]   | A port of a container that a route targets                                                                                                                         | SHAPE:294, 319, 321                                            |
|  [19]   | Whether a container's `image` must be by digest                                                                                                                    | SHAPE:211, 234, DESIGN:882                                     |
|  [20]   | Form of "an output of a part" in a container's `env`                                                                                                               | SHAPE:277, DESIGN:210                                          |
|  [21]   | What daemon `secrets` refers to: an app's `secret()`, or a name in the secret store                                                                                | DESIGN:673                                                     |
|  [22]   | Grammar of durations (`'2d'`, `'30s'`), and whether the prose defaults "10 seconds" and "50 MB" are written the same way                                           | SHAPE:234, 255, DESIGN:635, 678                                |
|  [23]   | Grammar of sizes (`'8GiB'` against "50 MB"), and of `limits.memory` and `limits.cpus`                                                                              | SHAPE:233, DESIGN:676, 678                                     |
|  [24]   | Forms of `ready.http` (`':9100/metrics'` against `'/health'`), and of `ready.tcp` and `ready.exec`                                                                 | SHAPE:255, 257, DESIGN:634                                     |
|  [25]   | Written form and set of `stop.signal`                                                                                                                              | DESIGN:635                                                     |
|  [26]   | `route` `host` as a label or a whole host name, the form of `path`, and fields for port, health path, and access policy                                            | SHAPE:294, 319, DESIGN:298                                     |
|  [27]   | Whether `search` at SHAPE:294 is the container of SHAPE:256 or the composed part of SHAPE:352                                                                      | SHAPE:256, 294, 352                                            |
|  [28]   | Whether `entry` is required, and the `entry` of the one `web` process an app with no `processes` declares                                                          | SHAPE:218, 222                                                 |
|  [29]   | `entry` and `processes` of an app whose source is `files` or `image`                                                                                               | SHAPE:192-194, 218, DESIGN:302                                 |
|  [30]   | Which of `build`, `cache`, and `env` each base takes                                                                                                               | SHAPE:203, DESIGN:736-742, 747                                 |
|  [31]   | Whether `rust` requires `bin`                                                                                                                                      | SHAPE:191, 199, DESIGN:739                                     |
|  [32]   | The `base` an `image` source prints, where the document tags a source by `base`                                                                                    | SHAPE:64, 583                                                  |
|  [33]   | Which accessor a `files` or `image` app receives, where accessors exist for four bases                                                                             | SHAPE:411, 412                                                 |
|  [34]   | Type of a setting value: text alone, or numbers and other plain values                                                                                             | SHAPE:176, 206, 336, 340                                       |
|  [35]   | Form of keys of `needs`, `settings`, and `processes`, which are not names (`logLevel`)                                                                             | SHAPE:105, 176-179, 407                                        |
|  [36]   | Casing of a field of two words in the document (`responseCache`), where each language follows its own naming                                                       | SHAPE:595, DESIGN:110                                          |
|  [37]   | Which fields of `account` are required                                                                                                                             | SHAPE:89-95, 107, DESIGN:94                                    |
|  [38]   | A vendor value for `registry`                                                                                                                                      | SHAPE:111, DESIGN:885                                          |
|  [39]   | Fields of vendor values and whether each is required: `hetzner.server`, `github.repository`, `tailscale.tailnet`, `cloudflare.r2`                                  | SHAPE:85, 90, 92, 121                                          |
|  [40]   | Default of `servers` with several machines under `'cluster'` and none stated                                                                                       | SHAPE:134, 317                                                 |
|  [41]   | How a form value names the category it serves, and two form values for one category                                                                                | SHAPE:121, 135, DESIGN:185                                     |
|  [42]   | Whether `members` can list two members of one category                                                                                                             | SHAPE:136, 159                                                 |
|  [43]   | Whether `machines` of a named environment can be empty                                                                                                             | SHAPE:130                                                      |
|  [44]   | Default and further words of `renew`                                                                                                                               | SHAPE:279, 280, 386                                            |
|  [45]   | `structure` as text or `{ folder, allow }`, and the list of hazard kinds                                                                                           | SHAPE:216, 217, DESIGN:421                                     |
|  [46]   | Extension names as packages (pgvector) or as extensions (`vector`)                                                                                                 | SHAPE:173, DESIGN:395                                          |
|  [47]   | Base folder of `file(path)`, `cache` folders, and `'dist'` under `from`                                                                                            | SHAPE:188, 193, 198, 254                                       |
|  [48]   | Options of a `sandbox` call beyond `lifetime` and `on`, and whether a sandbox call prints a document                                                               | SHAPE:386-390, DESIGN:1070                                     |
|  [49]   | Call shapes of `plan`, `apply`, `up`, `generate`, `connect`, `logs`, and `exec` as calls of the declaring package                                                  | SHAPE:366-376, 386                                             |
|  [50]   | Fields of a composed `part`: what `share` means, and the field for named output kinds                                                                              | SHAPE:352-359                                                  |
|  [51]   | Whether `schema` is one value or two                                                                                                                               | SHAPE:598, DESIGN:1250, ARCH:211                               |

## [08]-[CONTRADICTIONS]

Each row quotes both sides. Where a row can be read without conflict, its reading is given with the lines that support it.

| [INDEX] | [SUBJECT]                          | [ONE_SIDE]                                                                                                                                                        | [OTHER_SIDE]                                                                                                                                                      | [READINGS]                                                                                                                                                                                                |
| :-----: | :--------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | A bare ephemeral container         | SHAPE:281: "An ephemeral lifetime with a `keep.restart` other than `'never'` is refused", and DESIGN:632 gives `restart` the default "`'always'` for a container" | SHAPE:54: "Identity and source are required, every other field has a default"                                                                                     | The default of `restart` follows the lifetime, as DESIGN:662 gives Never for sandboxes and fixtures, unstated for a declared container. Or `container(name, { image, lifetime: ephemeral() })` is refused |
|  [02]   | A stop signal under a cluster      | DESIGN:635: "A signal under a cluster, unless the image states it"                                                                                                | DESIGN:1195: "Under a cluster `restart: 'never'` and `'on-failure'`, `attempts`, a `stop.signal`, and `ephemeral` and `expiring` lifetimes are refused by name"   | Decision [38] drops the exception of DESIGN:635, or states the rule short                                                                                                                                 |
|  [03]   | `attempts` under a cluster         | DESIGN:633: refused "A count under a cluster", with default "`'unlimited'`"                                                                                       | DESIGN:1195: "`attempts`" refused under a cluster                                                                                                                 | Decision [38] refuses any `attempts`, the default among them, or means a count as DESIGN:633 does                                                                                                         |
|  [04]   | `keep` of a daemon under a cluster | SHAPE:275: "a daemon stays a systemd unit on the node its `on` names, with every field honored", and DESIGN:687: "every row holds as written"                     | DESIGN:1195 refuses `restart: 'on-failure'` "Under a cluster", the daemon's default (DESIGN:632), and DESIGN:631 refuses `'login'` "under a cluster"              | The cluster refusals bind workloads alone, as SHAPE:274 words them ("a `keep` value a workload controller cannot honor"), or every kept thing of a cluster environment                                    |
|  [05]   | A source names a build output      | SHAPE:199: "A source names the app's project folder on a named base, never a build output", and DESIGN:728 the same                                               | SHAPE:210: "`files(folder, { from })` serves the named output folder of a base's build", and DESIGN:741: "The output folder of a base's build"                    | The rule binds the base value inside `from`, and `files` alone names an output, or the two lines conflict                                                                                                 |
|  [06]   | Base folder of a path in a source  | SHAPE:198: "A path in a source value is read from the repository's root, where the definition sits"                                                               | SHAPE:193: `files('dist', { from: node('./apps/docs') })`, where `'dist'` is "the named output folder of a base's build" (SHAPE:210)                              | `'dist'` is `<root>/dist` by SHAPE:198, or the output folder of the build of `./apps/docs` by SHAPE:210                                                                                                   |
|  [07]   | `schema`                           | SHAPE:598: "A document carries the version of its schema, the release that printed it, and the engine refuses any release but its own"                            | DESIGN:1250: "A document states the release that printed it as `schema`", and document.rs:48-49 holds one `schema` field                                          | SHAPE:598 names one value twice in apposition, which DESIGN:1250 and the code match, or two values. ARCH:211 says "A schema version field" and supports either                                            |
|  [08]   | A function in a declaration        | SHAPE:51: "No function, class instance, or open handle sits in a declaration"                                                                                     | SHAPE:124: `instance(postgres, 'main', { on: box, major: 19 })` passes the builder `postgres` uncalled                                                            | The kernel prints the function as a member word, and no function reaches the document, or the sketch breaks rule [05]                                                                                     |
|  [09]   | Whether `files` is a base          | SHAPE:64: "Base is what an app's source names: `node`, `python`, `dotnet`, `rust`, or `files`"                                                                    | DESIGN:52: a base is an "Ecosystem an app's source names, with its package manager and base image", and SHAPE:411 lists accessors for four bases, without `files` | `files` is a base with no package manager and no accessor, or a source that is no base, as DESIGN:741 gives it "That base's own" build through `from`                                                     |
|  [10]   | Default of `forms`                 | SHAPE:135: `forms` default "None"                                                                                                                                 | DESIGN:97: "`forms`, `members`, `backup`" with default "Catalog defaults, and no backup"                                                                          | DESIGN:97 gives one default per field and leaves `forms` out, or gives `forms` the catalog default                                                                                                        |
|  [11]   | Wording of the name rule           | SHAPE:105: "a lowercase letter, then lowercase letters, digits, and inner hyphens"                                                                                | document.rs:14: "a name: a letter, then lowercase letters, digits, and inner hyphens", where the check at document.rs:56 takes `a` to `z` first                   | The refusal's text drops "lowercase", and the check matches SHAPE:105                                                                                                                                     |

## [09]-[NOT_READ]

- `DESIGN.md` sections 14, 15, and 17, and sections 01 and 02 read beside the asked range
- `BRIEF.md` sections 01 to 03, 06 to 09, and 11
- `ARCHITECTURE.md` sections 01 to 03, 04.2 to 04.4, 05, 06.1 to 06.4, and 09, and section 07 read in passing
- `ORIGIN.md`, and every file of `docs/research` but `versions.md` and `builder-review.md`, read for form alone
- Golden documents under `tests/fixtures`, the TypeScript and Python kernels and builders under `packages`, and any `zirbana.schema.json`
- Every crate source but `crates/types/src/document.rs`
