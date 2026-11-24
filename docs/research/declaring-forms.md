# [DECLARING_FORMS]

Facts on what a consumer writes, what a document prints, and what a generator emits for every vendor value, member value, base, and option, read on 2026-11-24 for the choice of where option types sit: what the landed declaring packages give a consumer today, five whole definitions in TypeScript and Python with C# sketched and the document each prints under decisions [99] to [113] of `DESIGN.md`, the tag and path of each value, how an option only some forms support reaches a builder and a refusal, what each language's editor completes and its checker refuses as measured on the newest tools, where the landed description has no place for what a builder needs, how six peers give a consumer per-vendor modules from one schema, and what a consumer observes under each arrangement of the Rust side. Files read: `CLAUDE.md`, `STANDARD.md`, `BRIEF.md`, and `SHAPE.md` whole, `DESIGN.md` sections 03 to 06 and 16, `ARCHITECTURE.md` sections 04 and 06, `research/shapes.md` and `research/environment.md` whole, every file of `crates/types/src` and `crates/codegen/src`, `zirbana.schema.json`, `xtask/src/lib.rs`, both kernels and generated modules, `packages/javascript/zirbana/package.json`, `packages/python/zirbana/pyproject.toml`, `packages/python/zirbana/tests/test_fixtures.py`, the golden documents under `tests/fixtures` and `tests/ahead`, and `tests/src/local.rs`, at commit `6e59de2` with the uncommitted Python generator, kernel, and `backend.py` files of the working tree. Language facts come from TypeScript 7.1.0-beta's language server, ty 0.0.109 (2026-11-23), Pyright 1.1.414, and the .NET SDK 11.0.100, each run on a scratch module. Peers were read from source at their newest tags. A citation is `FILE:line` as `research/environment.md` writes it, `env` is that file cited by section and row, and a source outside the repository is `<owner>/<repo>@<tag>:<path>:<line>`. Facts `env` records are cited and not repeated. This file records facts and decides nothing: no row picks an arrangement, closes a gap, or proposes a type. Citations into `crates/types/src/app.rs`, `account.rs`, `document.rs`, `environment.rs`, and `local.rs`, and bare line numbers of those files, read the tree at `9bcbca3`, before commit `77f5231` moved them to `crates/document/src`.

## [01]-[LANDED_SURFACE]

What a consumer meets in the declaring packages as they stand:

| [INDEX] | [FACT]                                                                                                                                                       | [SOURCE]                                                                         |
| :-----: | :----------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------- |
|  [01]   | Builders generated are `backend`, `app`, `container`, `daemon`, `file`, `ephemeral`, `expiring`, `stable`, all in module `zirbana`                           | `packages/javascript/zirbana/src/generated/zirbana.ts`, `_generated/__init__.py` |
|  [02]   | No source, request, or setting holds a builder mark, so `node`, `postgres`, `queue`, `setting`, and `secret` have no generated form                          | `zirbana.schema.json` `$defs.Source`, `.Request`, `.Setting`                     |
|  [03]   | A writer today states a source as `{ node: { folder } }` and a request as `{ postgres: {...} }` or `'bucket'`, typed by a union                              | `zirbana.ts` `Base`, `_generated/__init__.py:285-294`                            |
|  [04]   | Golden documents of the catalog slice hold no definition, "since no builder of a request exists"                                                             | `tests/ahead/catalog/catalog.rs:25-26`                                           |
|  [05]   | A record with no builder is an object literal in TypeScript and a dict typed by `TypedDict` in Python (`local={...}`, `keep={...}`)                          | `tests/fixtures/keep/backend.py:7-8`, `python/builders.rs:197-228`               |
|  [06]   | A list of at least one item is `tuple[str, *tuple[str, ...]]` in Python, so `command=["a"]` and `command=()` both fail ty                                    | `python/builders.rs:167-170`, scratch run of ty 0.0.109                          |
|  [07]   | A builder's module is one text, `zirbana`, read from `x-zirbana.builder.module`                                                                              | `crates/codegen/src/description.rs:119-124`                                      |
|  [08]   | TypeScript writes module `<m>` to `src/generated/<m>.ts`, so `zirbana/hetzner` lands at `src/generated/zirbana/hetzner.ts`                                   | `typescript/builders.rs:31`                                                      |
|  [09]   | Python writes `zirbana/hetzner` to `python/zirbana/_generated/hetzner.py`, imported as `zirbana._generated.hetzner`                                          | `python/builders.rs:88-91, 148-151`                                              |
|  [10]   | `zirbana/__init__.py` star-imports `zirbana._generated` alone, and no `zirbana/hetzner.py` exists                                                            | `packages/python/zirbana/python/zirbana/__init__.py:3`                           |
|  [11]   | No C# generator exists: `codegen` holds a C# accessor stub alone                                                                                             | `crates/codegen/src/csharp.rs:1-3`, `xtask/src/lib.rs:59-60`                     |
|  [12]   | Python spells a builder in snake case and appends `_` to a keyword; the document's tag stays the description's word                                          | `python/builders.rs:105-110, 298-300`                                            |
|  [13]   | Two builders of one name in one module are not refused by the description reader                                                                             | `description.rs:361-364`                                                         |
|  [14]   | `x-zirbana` holds four roles: `builder` with name, module, positional; `fill`; `identity`; `kind`                                                            | `description.rs:114-128`, `document.rs:3-5`                                      |
|  [15]   | A union of known words and open text prints as `'a' \| string` in TypeScript and `Literal["a"] \| str` in Python                                             | `typescript/builders.rs:63`, `python/builders.rs:173-184`                        |
|  [16]   | Property vocabulary per request is a match in `types`, `HOST` to `POOL_URL` for `postgres`, `STORE`, `URL`, `NAME` for a queue                               | `crates/types/src/app.rs:381-387`                                                |
|  [17]   | `ready` reads its probe untagged, so a refused `within` inside a probe is refused at `keep.ready`, not `keep.ready.within`                                   | `crates/types/src/keep.rs:69-80`, `tests/src/local.rs:169`                       |
|  [18]   | `xtask` derives the description as `schema_for!(Document)` and generates TypeScript and Python from it                                                       | `xtask/src/lib.rs:58-60`                                                         |
|  [19]   | `catalog` holds `Category`, `Member`, `Form` with `Machine` alone, and pins, limits, and properties as `const` data, with no option type and no `JsonSchema` | `crates/catalog/src/lib.rs:18-84`                                                |
|  [20]   | The property lists sit twice: `catalog`'s `PROPERTIES` per category, and the match of row [16] in `types`                                                    | `crates/catalog/src/relational_database.rs:6`, `queue.rs:6`, `app.rs:381-387`    |
|  [21]   | `providers` holds one module per vendor (`backblaze`, `cloudflare`, `doppler`, `github`, `hetzner`) with each vendor value as a `JsonSchema` type            | `crates/providers/src/lib.rs:1-10`                                               |

- Row [13]: TypeScript refuses two `export function postgres` in one file with TS2323 and TS2393 (scratch run of TypeScript 7.1.0-beta), and a second Python `def` replaces the first with no error
- Row [09]: `from zirbana import hetzner` raises `ImportError` until a module `zirbana/hetzner.py` exists or `__init__.py` imports one under that name

## [02]-[DEFINITIONS]

Five definitions. Vendor values follow `SHAPE.md`, plans and regions are values each vendor accepts, and each document applies decisions [99] to [113]: no default is printed, an identity is `<kind>:<name>`, a value with forms is tagged by its builder's name. Where the environment and vendors slices have not landed, a document prints `SHAPE.md`'s own form and the row names the undecided part.

### [02.1]-[ACCOUNT_AND_MACHINES]

One rented machine, one owned machine, two zones, a private network, a secret store, a store bucket, a backup target of another vendor, and a registry.

```typescript
// backend.ts
import { backend, environment, machine, ssh } from 'zirbana';
import { backblaze } from 'zirbana/backblaze';
import { cloudflare } from 'zirbana/cloudflare';
import { doppler } from 'zirbana/doppler';
import { github } from 'zirbana/github';
import { hetzner } from 'zirbana/hetzner';
import { tailscale } from 'zirbana/tailscale';

const web = machine('web', hetzner.server({ size: 'cx32', region: 'fsn1' }));
const box = machine('box', ssh({ host: '203.0.113.7', user: 'deploy' }));
const site = cloudflare.zone('example.com');
const docs = cloudflare.zone('example.org');

export default backend('studio', {
    account: {
        repository: github.repository({ visibility: 'private', merge: 'squash' }),
        zones: [site, docs],
        network: tailscale.tailnet(),
        secrets: doppler.project('studio'),
        store: backblaze.b2('studio-state'),
        registry: github.registry(),
    },
    environments: [environment('production', { machines: [web, box], on: web, backup: cloudflare.r2('studio-backup') })],
});
```

```python
# backend.py
from zirbana import backblaze, backend, cloudflare, doppler, emit, environment, github, hetzner, machine, ssh, tailscale

web = machine("web", hetzner.server(size="cx32", region="fsn1"))
box = machine("box", ssh(host="203.0.113.7", user="deploy"))
site = cloudflare.zone("example.com")
docs = cloudflare.zone("example.org")

emit(
    backend(
        "studio",
        account={
            "repository": github.repository(visibility="private", merge="squash"),
            "zones": [site, docs],
            "network": tailscale.tailnet(),
            "secrets": doppler.project("studio"),
            "store": backblaze.b2("studio-state"),
            "registry": github.registry(),
        },
        environments=[environment("production", machines=[web, box], on=web, backup=cloudflare.r2("studio-backup"))],
    )
)
```

```csharp
#:package Zirbana@<version>
var web = Machine("web", Hetzner.Server(size: "cx32", region: "fsn1"));
var box = Machine("box", Ssh(host: "203.0.113.7", user: "deploy"));
var (site, docs) = (Cloudflare.Zone("example.com"), Cloudflare.Zone("example.org"));
Emit(Backend("studio",
    account: new(repository: Github.Repository(visibility: "private", merge: "squash"), zones: [site, docs], network: Tailscale.Tailnet(),
                 secrets: Doppler.Project("studio"), store: Backblaze.B2("studio-state"), registry: Github.Registry()),
    environments: [Environment("production", machines: [web, box], on: web, backup: Cloudflare.R2("studio-backup"))]));
```

```json
{
    "schema": "<version>",
    "backend": "studio",
    "account": {
        "repository": { "repository": { "visibility": "private", "merge": "squash" } },
        "zones": [{ "cloudflare.zone": { "id": "zone:example.com" } }, { "cloudflare.zone": { "id": "zone:example.org" } }],
        "network": "tailnet",
        "secrets": { "project": { "name": "studio" } },
        "store": { "b2": { "bucket": "studio-state" } },
        "registry": "registry"
    },
    "machines": [
        { "id": "machine:web", "form": { "server": { "size": "cx32", "region": "fsn1" } } },
        { "id": "machine:box", "form": { "ssh": { "host": "203.0.113.7", "user": "deploy" } } }
    ],
    "environments": [{ "id": "environment:production", "machines": ["machine:web", "machine:box"], "on": "machine:web", "backup": { "r2": { "bucket": "studio-backup" } } }]
}
```

| [INDEX] | [VALUE]         | [IMPORT]             | [TS_AND_PY]                          | [CSHARP]               | [TAG]             | [FIELDS]                              | [UNLANDED]                                                     |
| :-----: | :-------------- | :------------------- | :----------------------------------- | :--------------------- | :---------------- | :------------------------------------ | :------------------------------------------------------------- |
|  [01]   | Rented machine  | `zirbana/hetzner`    | `hetzner.server`                     | `Hetzner.Server`       | `server`          | `size`, `region`                      | Field name `form`, `env` 07[02]; root `machines`, `env` 07[03] |
|  [02]   | Owned machine   | `zirbana`            | `ssh`                                | `Ssh`                  | `ssh`             | `host`, `user`                        | None beyond row [01]                                           |
|  [03]   | Zone            | `zirbana/cloudflare` | `cloudflare.zone`                    | `Cloudflare.Zone`      | `cloudflare.zone` | `id`, by position, as `zone:<domain>` | Identity of a zone, `env` 03.1[04]                             |
|  [04]   | Private network | `zirbana/tailscale`  | `tailscale.tailnet`                  | `Tailscale.Tailnet`    | Word `tailnet`    | None                                  | What it names, `env` 07[06]                                    |
|  [05]   | Secret store    | `zirbana/doppler`    | `doppler.project`                    | `Doppler.Project`      | `project`         | `name`, by position                   | None                                                           |
|  [06]   | Store           | `zirbana/backblaze`  | `backblaze.b2`                       | `Backblaze.B2`         | `b2`              | `bucket`, by position                 | None                                                           |
|  [07]   | Backup target   | `zirbana/cloudflare` | `cloudflare.r2`                      | `Cloudflare.R2`        | `r2`              | `bucket`, by position                 | One builder, two shapes, section 03.3                          |
|  [08]   | Registry        | `zirbana/github`     | `github.registry`                    | `Github.Registry`      | Word `registry`   | None                                  | No vendor value drawn, `shapes` 07[38]                         |
|  [09]   | Repository      | `zirbana/github`     | `github.repository`                  | `Github.Repository`    | `repository`      | `visibility`, `merge`                 | Name of the repository, `env` 07[04]                           |
|  [10]   | Account         | None                 | Object literal in TS, dict in Python | `new(...)` of a record | None              | Six fields                            | No builder: as `local` today, section 01 row [05]              |

- `heck`'s upper camel case of `github` is `Github`, the spelling `python/builders.rs:114` and a C# generator would take from the description's word, where the vendor writes GitHub
- The document says Hetzner nowhere: `server` names Hetzner only while no other vendor's machine builder is named `server` (section 03.2)
- A field and the builder it takes share a word where a vendor names its resource as the field is named: `"repository": { "repository": ... }`, `"registry": "registry"`

### [02.2]-[ENVIRONMENT]

An environment that overrides one category's form, names another member with its own values, and states an instance with a held major on a second machine:

```typescript
import { environment, instance, postgres, rustfs } from 'zirbana';
import { cloudflare } from 'zirbana/cloudflare';

export const production = environment('production', {
    machines: [web, box],
    on: web,
    forms: [cloudflare.r2()],
    members: [rustfs({ console: true })],
    instances: [instance(postgres, 'main', { on: box, major: 19 })],
});
```

```python
from zirbana import cloudflare, environment, instance, postgres, rustfs

production = environment(
    "production",
    machines=[web, box],
    on=web,
    forms=[cloudflare.r2()],
    members=[rustfs(console=True)],
    instances=[instance(postgres, "main", on=box, major=19)],
)
```

```csharp
var production = Environment("production", machines: [web, box], on: web, forms: [Cloudflare.R2()],
                             members: [Rustfs(console: true)], instances: [Instance(Postgres, "main", on: box, major: 19)]);
```

```json
{
    "id": "environment:production",
    "machines": ["machine:web", "machine:box"],
    "on": "machine:web",
    "forms": ["r2"],
    "members": [{ "rustfs": { "console": true } }],
    "instances": [{ "member": "postgres", "id": "instance:main", "on": "machine:box", "major": 19 }]
}
```

- `rustfs({ console: true })` names an option for illustration alone: no member option is drawn in the specs (`shapes` 07[08])
- `cloudflare.r2()` and `rustfs` both serve object storage (DESIGN:228), and `forms` wins over every other choice (DESIGN:184-187): no line states whether R2 is a form of RustFS, of SeaweedFS, or of the category
- Where R2 is a form of RustFS, `console` is an option R2 lacks and planning refuses it by name (BRIEF:96); where R2 is a form of the category, the member value has no effect and no line refuses it
- `cloudflare.r2()` takes no field here and `cloudflare.r2('studio-backup')` takes a bucket in section 02.1, so one builder name prints a word in `forms` and a record in `backup`
- `instance(postgres, ...)` passes the request builder uncalled, `env` 03.3, and the member word and an instance's identity are undecided, `env` 03.1[01]-[03]
- `members: [postgres({...})]` cannot name the PostgreSQL member with values from module `zirbana`, since `postgres` there is the request builder (section 01 row [13])

### [02.3]-[APPS]

Three apps on three bases with every source option, requests with options, a shared named queue, settings, and processes with `keep`:

```typescript
// apps/shared.ts
import { queue } from 'zirbana';
export const uploads = queue('uploads');

// apps/portfolio/app.ts
import { app, bucket, cache, node, postgres, secret, setting, stream } from 'zirbana';
import { uploads } from '../shared.ts';

const apiUrl = setting('https://api.example.com');
export const portfolio = app('portfolio', node('./apps/portfolio', { build: ['pnpm', 'run', 'bundle'], cache: ['.cache'], env: { API_URL: apiUrl } }), {
    needs: {
        db: postgres({ extensions: ['vector'], structure: { folder: './sql', allow: ['delete_column'] } }),
        files: bucket(), cache: cache(), events: stream(), uploads,
    },
    settings: { apiUrl, logLevel: setting('info'), stripeKey: secret() },
    processes: {
        web: { entry: 'dist/server.js', port: 3000, keep: { ready: { http: '/health', within: '30s' }, stop: { signal: 'INT', within: '20s' } } },
        work: { entry: 'dist/work.js', replicas: 2, keep: { restart: 'on-failure', attempts: 5 } },
    },
});

// apps/ingest/app.ts
import { app, python, queue } from 'zirbana';
import { uploads } from '../shared.ts';
export const ingest = app('ingest', python('./apps/ingest', { build: ['uv', 'run', 'compile'], cache: ['.cache/compile'] }), {
    needs: { uploads, jobs: queue() },
    processes: { work: { entry: 'ingest/main.py', keep: { start: 'boot', restart: 'always' } } },
});

// apps/tiler/app.ts
import { app, rust, setting } from 'zirbana';
const tileSize = setting('512');
export const tiler = app('tiler', rust('./apps/tiler', { bin: 'tiler', build: ['cargo', 'build', '--release', '--bin', 'tiler'], cache: ['target'], env: { TILE_SIZE: tileSize } }), {
    settings: { tileSize },
    processes: { web: { port: 8080, replicas: 2, keep: { ready: { tcp: 8080 } } } },
});
```

```python
# apps/portfolio/app.py
from zirbana import app, bucket, cache, node, postgres, secret, setting, stream
from apps.shared import uploads

api_url = setting("https://api.example.com")
portfolio = app(
    "portfolio",
    node("./apps/portfolio", build=("pnpm", "run", "bundle"), cache=[".cache"], env={"API_URL": api_url}),
    needs={
        "db": postgres(extensions=["vector"], structure={"folder": "./sql", "allow": ["delete_column"]}),
        "files": bucket(), "cache": cache(), "events": stream(), "uploads": uploads,
    },
    settings={"apiUrl": api_url, "logLevel": setting("info"), "stripeKey": secret()},
    processes={
        "web": {"entry": "dist/server.js", "port": 3000, "keep": {"ready": {"http": "/health", "within": "30s"}, "stop": {"signal": "INT", "within": "20s"}}},
        "work": {"entry": "dist/work.js", "replicas": 2, "keep": {"restart": "on-failure", "attempts": 5}},
    },
)
```

```csharp
var apiUrl = Setting("https://api.example.com");
var portfolio = App("portfolio", Node("./apps/portfolio", build: ["pnpm", "run", "bundle"], cache: [".cache"], env: new() { ["API_URL"] = apiUrl }),
    needs: new() { ["db"] = Postgres(extensions: ["vector"], structure: new(folder: "./sql", allow: ["delete_column"])), ["files"] = Bucket(), ["uploads"] = uploads },
    settings: new() { ["apiUrl"] = apiUrl, ["stripeKey"] = Secret() },
    processes: new() { ["web"] = new(entry: "dist/server.js", port: 3000, keep: new(ready: new HttpProbe(http: "/health"))) });
```

```json
{
    "id": "app:portfolio",
    "source": { "node": { "folder": "./apps/portfolio", "build": ["pnpm", "run", "bundle"], "cache": [".cache"], "env": { "API_URL": "apiUrl" } } },
    "needs": {
        "db": { "postgres": { "extensions": ["vector"], "structure": { "folder": "./sql", "allow": ["delete_column"] } } },
        "files": "bucket", "cache": "cache", "events": "stream", "uploads": { "queue": { "name": "uploads" } }
    },
    "settings": { "apiUrl": { "setting": "https://api.example.com" }, "logLevel": { "setting": "info" }, "stripeKey": "secret" },
    "processes": {
        "web": { "entry": "dist/server.js", "port": 3000, "keep": { "ready": { "http": "/health", "within": "30s" }, "stop": { "signal": "INT", "within": "20s" } } },
        "work": { "entry": "dist/work.js", "replicas": 2, "keep": { "restart": "on-failure", "attempts": 5 } }
    }
}
```

- `env` of a source holds the key of a setting (`"API_URL": "apiUrl"`, `app.rs:90-94`), where `SHAPE.md` passes the setting value (SHAPE:206): `setting('<url>')` returns `{ setting: '<url>' }`, which holds no key, so a builder cannot print the key from the value it is given
- A writer who passes text today writes `env: { API_URL: 'apiUrl' }`, which the generated type `{ readonly [key: string]: string }` accepts, and a misspelled key fails at check as `Refusal::Unresolved`, naming the key its app's `settings` does not hold (`app.rs:407-414`), not in the editor
- `uploads` is one value in two apps' `needs`, printed `{ "queue": { "name": "uploads" } }` in each, and a second `queue('uploads')` with other options fails at check (SHAPE:215)
- Python takes `build` as a tuple and `cache` as a list, since `build` holds at least one item and `cache` may be empty (section 01 row [06])
- C# states a record with no builder through `new(...)`, and a probe of `ready` needs its variant named (`new HttpProbe(...)`), since `Ready` is a union of a word and three records
- `ready: { tcp: 8080 }` and `ready: { http: '/health' }` decode through untagged variants, so their refused fields keep the path `keep.ready` alone (section 01 row [17])

### [02.4]-[LOCAL_ALONE]

A project with `local` alone is the landed golden document `tests/fixtures/local`: `backend.ts` and `backend.py` print `document.json` and the gate checks both. It imports from `zirbana` alone, prints no `account`, and holds no vendor value, so no arrangement of option types changes what it writes or prints.

### [02.5]-[A_LATER_RELEASE]

The definitions of sections 02.1 and 02.2 after a writer adds a vendor this product gains in a later release, and states an option only one form of a member supports:

```typescript
import { machine } from 'zirbana';
import { vultr } from 'zirbana/vultr';

const edge = machine('edge', vultr.instance({ plan: 'vc2-1c-1gb', region: 'ams' }));
environment('production', { machines: [web, box, edge], on: web, forms: [vultr.objectStorage()], members: [rustfs({ console: true })] });
```

```python
from zirbana import machine, rustfs, vultr

edge = machine("edge", vultr.instance(plan="vc2-1c-1gb", region="ams"))
environment("production", machines=[web, box, edge], on=web, forms=[vultr.object_storage()], members=[rustfs(console=True)])
```

```json
{
    "machines": [{ "id": "machine:edge", "form": { "instance": { "plan": "vc2-1c-1gb", "region": "ams" } } }],
    "environments": [{ "id": "environment:production", "forms": ["objectStorage"], "members": [{ "rustfs": { "console": true } }] }]
}
```

- `vultr` exists in the declaring package of the release that adds it alone, since builders are generated and committed per release (BRIEF:249) and one version serves every package (BRIEF:227, ARCH:284)
- An older engine refuses a document of the newer release by `schema` before it reads `instance` (DESIGN:1250), so a writer raises `zirbana` and the engine with it
- Vultr's provider names its machine `vultr_instance`, so a builder named for the resource prints `instance`, a word `zirbana` already gives `instance(member, name, ...)` (SHAPE:124)
- `objectStorage` is a field of two words: the tag stays `objectStorage` in the document, Python spells the builder `object_storage`, and C# `ObjectStorage` (section 01 row [12], `shapes` 07[36])
- `console` is a RustFS option its self-hosted form alone runs, so under `vultr.objectStorage()` planning refuses it with part, option, and form named (BRIEF:96, SHAPE:646), and no type checker refuses it, section 04

## [03]-[TAGS_AND_PATHS]

### [03.1]-[TAG_AND_PATH]

| [INDEX] | [FACT]                                                                                                                                             | [SOURCE]                         |
| :-----: | :------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------- |
|  [01]   | A value with fields is one key, its builder's name, holding its fields, and a value with none is that name as a word                               | DESIGN:1258                      |
|  [02]   | The decoder reads the one key as a word of a closed enum, then decodes its value with the path kept, so a refused field is `<field>.<tag>.<inner>` | `app.rs:290-305, 346-374`        |
|  [03]   | A path through an untagged enum stops at the enum's field, as `keep.ready` shows                                                                   | `tests/src/local.rs:164-169`     |
|  [04]   | The generator takes a one-key record as tagged only where its key equals the builder's name                                                        | `description.rs:297-303`         |
|  [05]   | An unknown key inside a form is refused, and so is a second key beside the tag                                                                     | DESIGN:1258, `tests/src/apps.rs` |

- A refused field keeps its path because the tag is a key of the JSON and `serde_path_to_error` records each key it enters: `machines[0].form.server.size` names the field and the vendor value it sits in
- Row [04] means `SHAPE.md`'s `{ "hetzner": { "size", "region" } }` (SHAPE:582) is generated as a tagged form only by a builder named `hetzner`, `env` 07[01]

### [03.2]-[ONE_TAG_PER_FIELD]

The tag is the one discriminator of a field that holds values of several vendors, so two builders of one name in one field are two forms the decoder cannot tell apart. Resource names registered by the newest provider of each vendor, read from source on 2026-11-24 (`hcloud` `v1.70.2`, `vultr` `v2.33.2` of 2026-10-14, `linode` `v4.10.0` of 2026-11-19, `aws` `v6.74.0` of 2026-11-23, `digitalocean` `v2.109.0` of 2026-11-20, and `env` 05.1 for the rest):

| [INDEX] | [FIELD]              | [VENDOR]     | [PROVIDER_RESOURCE]    | [TAG_BY_RESOURCE] | [COLLIDES_WITH]                                         |
| :-----: | :------------------- | :----------- | :--------------------- | :---------------- | :------------------------------------------------------ |
|  [01]   | Machine capacity     | Hetzner      | `hcloud_server`        | `server`          | None                                                    |
|  [02]   | Machine capacity     | Vultr        | `vultr_instance`       | `instance`        | Linode, AWS, and the `instance` builder of `zirbana`    |
|  [03]   | Machine capacity     | Linode       | `linode_instance`      | `instance`        | Vultr                                                   |
|  [04]   | Machine capacity     | AWS          | `aws_instance`         | `instance`        | Vultr, Linode                                           |
|  [05]   | Machine capacity     | DigitalOcean | `digitalocean_droplet` | `droplet`         | None                                                    |
|  [06]   | Store, backup, forms | Backblaze    | `b2_bucket`            | `b2`, as drawn    | None                                                    |
|  [07]   | Store, backup, forms | Cloudflare   | `cloudflare_r2_bucket` | `r2`, as drawn    | None                                                    |
|  [08]   | Store, backup, forms | AWS          | `aws_s3_bucket`        | `bucket`          | The `bucket` request builder of `zirbana`               |
|  [09]   | Repository           | GitHub       | `github_repository`    | `repository`      | None read: GitLab's provider is not published on GitHub |

- Registrations: `vultr/terraform-provider-vultr@v2.33.2:vultr/provider.go:51, 67`, `linode/terraform-provider-linode@v4.10.0:linode/instance/resource.go:185`, `hashicorp/terraform-provider-aws@v6.74.0:internal/service/ec2/ec2_instance.go:50` and `internal/service/s3/bucket.go:68`, `digitalocean/terraform-provider-digitalocean@v2.109.0:digitalocean/provider.go:232`
- A field-level collision is a decode ambiguity, and a module-level one is a name clash: `vultr.instance` and `instance` sit in two modules of TypeScript and Python and collide in no source file, and `{ "instance": {...} }` under a machine and `instance` rows under `instances` sit in two fields of the document
- `schemars` names a second type of one schema name with a number, `Server2`, `Instance2` (`schemars-1.2.3/src/generate.rs:340-346` under `~/.cargo/registry/src`), and the generators print each `$defs` name as a type name, so two vendors' `Server` types reach TypeScript and Python as `Server` and `Server2` unless one is renamed
- `schemars` 1.2.3 names a generic type by its own name with no parameter (`schemars_derive-1.2.3/src/ast/mod.rs:79-87`), so a `Document<V>` keeps the root title `Document`

### [03.3]-[ONE_BUILDER_TWO_SHAPES]

`cloudflare.r2()` under `forms` takes no field (SHAPE:121) and a store builder takes a bucket (`backblaze.b2('<bucket>')`, SHAPE:94, 123). An R2 bucket as `backup` takes its bucket, so one builder name meets two shapes, word and record, in two fields. Under DESIGN:1258 both print tag `r2`, one as a word and one as a key. A generated builder has one signature, so the two shapes are one builder with an optional argument or two builders of two names.

## [04]-[FORM_OPTIONS]

How an option only some forms support reaches a writer, in what the specs state and what the code holds:

| [INDEX] | [STEP]              | [STATED]                                                                                  | [CODE_HOLDS]                                                            | [SOURCE]                                     |
| :-----: | :------------------ | :---------------------------------------------------------------------------------------- | :---------------------------------------------------------------------- | :------------------------------------------- |
|  [01]   | Mark on the field   | "An option carries an annotation of the forms that support it"                            | No `x-zirbana` role holds forms                                         | ARCH:504, `description.rs:114-128`           |
|  [02]   | Doc comment         | "each generated builder's doc comment carries that mark"                                  | Doc comments print a field's `description` alone                        | DESIGN:197, `typescript/builders.rs:91, 144` |
|  [03]   | Refusal at planning | "a plan refuses it by name under a form that lacks it", with part, option, and form       | No refusal variant names an option or a form                            | SHAPE:597, 646, `refusal.rs:16-48`           |
|  [04]   | Which form applies  | Chosen at resolve from `forms`, `hosting`, `scheduling`, and the member's forms           | The resolver resolves `local` and apps' requests on this computer alone | DESIGN:184-187, `crates/resolver/src/lib.rs` |
|  [05]   | Type checker        | Nothing: a form is chosen in the environment, and a member value is written apart from it | None                                                                    | SHAPE:121-124                                |

- A builder's argument types cannot depend on the form: the environment that picks the form is another value, often another file, and a type that varies with it is a generic that carries meaning, which ARCH:213 and SHAPE:56 rule out
- The same option can take another closed set per form: R2 closes `location` to `apac`, `eeur`, `enam`, `weur`, `wnam`, `oc` (`env` 05.4[03]), where a self-hosted bucket has no location
- A doc comment can state the mark as text a writer reads on hover (`Self-hosted forms alone`), and the refusal at planning is the one check, at plan time, before anything changes

## [05]-[EDITORS]

What each language's editor completes and its type checker refuses, measured on scratch modules shaped as the generators would emit them:

| [INDEX] | [CASE]                                             | [TYPESCRIPT_7_1]                                          | [PYTHON]                                                                    | [CSHARP_15]                                       |
| :-----: | :------------------------------------------------- | :-------------------------------------------------------- | :-------------------------------------------------------------------------- | :------------------------------------------------ |
|  [01]   | Vendor module path                                 | `'zirbana/'` completes `hetzner` from `exports`           | ty and Pyright complete `hetzner`, a submodule file                         | `Hetzner` resolves under `using Zirbana;`         |
|  [02]   | Builder of a vendor                                | `hetzner.` completes `server`                             | ty completes `server`, with its module's imports                            | `Hetzner.Server(...)` compiles                    |
|  [03]   | Known names of an open set, `'a' \| (string & {})` | Completes `cax11`, `cx22`, `cx32`                         | No equivalent idiom                                                         | No literal type: constants (`Hetzner.Sizes.Cx22`) |
|  [04]   | Open set as `'a' \| string`                        | Widens to `string`, completes nothing                     | `Literal[...] \| str`: Pyright 1.1.414 completes each word, ty 0.0.109 none | `string`                                          |
|  [05]   | Closed set                                         | Completes and refuses another word                        | `Literal[...]`: both complete and refuse another word                       | No literal type: enum or constants                |
|  [06]   | Misspelled option                                  | TS2353 "Object literal may only specify known properties" | ty `unknown-argument`                                                       | CS1739 "does not have a parameter named"          |
|  [07]   | Option only some forms support                     | Accepted                                                  | Accepted                                                                    | Accepted                                          |
|  [08]   | Record with no builder                             | Object literal, checked by its type                       | Dict checked as a `TypedDict`                                               | `new(...)` of a record                            |

- TypeScript: completions came from `tsc --lsp --stdio` of 7.1.0-beta on `textDocument/completion`; this settles the open item of `env` 08 for TypeScript 7.1
- TypeScript: `export namespace hetzner { ... }` is refused under `erasableSyntaxOnly` with TS1294, and `export * as hetzner from './server.ts'` passes, so a vendor object is an ES namespace re-export or a `const` object
- Python: `from zirbana import hetzner` with `zirbana/hetzner.py` holding `def server(*, size, region=None)` passes ty, and `sise=` fails it; ty lists `Literal` and `TypedDict` among `hetzner.` completions, the names the module imported
- C#: the .NET SDK 11.0.100 compiles and runs a file-based program with `public union Pet(Cat, Dog);`, an implicit conversion from `Cat`, and an exhaustive `switch`, so C# 15 holds unions of types; it has no literal string type, so an open set of words is `string` with constants
- C#: `Hetzner.Server(...)` resolves from a static class `Hetzner` in namespace `Zirbana` once `using Zirbana;` is in scope, which a global using of `build/Zirbana.props` gives (ARCH:245)

## [06]-[DESCRIPTION_GAPS]

What a builder needs that the landed description has no place for. `x-zirbana` holds `builder`, `fill`, `identity`, and `kind` (section 01 row [14]):

| [INDEX] | [NEED]                                                                   | [STATED_AT]               | [DESCRIPTION_TODAY]                                                                                   |
| :-----: | :----------------------------------------------------------------------- | :------------------------ | :---------------------------------------------------------------------------------------------------- |
|  [01]   | Forms that support each option                                           | ARCH:196, 504, DESIGN:197 | No role                                                                                               |
|  [02]   | Outputs a member gives an accessor                                       | ARCH:196, DESIGN:207      | No role: a match in `types`, `app.rs:381-387`                                                         |
|  [03]   | Defaults, for a doc comment                                              | ARCH:196                  | None, and a document holds none (DESIGN:1256), so the resolver's value has no path into a doc comment |
|  [04]   | Known names beside open text, printed so an editor completes             | SHAPE:49, 102             | A union of words and text prints `\| string`, which completes nothing                                 |
|  [05]   | The vendor object a module exports (`hetzner` of `zirbana/hetzner`)      | SHAPE:81, 564, 571        | `module` is a path; no name of the object, and Python's path is `_generated`                          |
|  [06]   | The category a form or member value serves                               | DESIGN:185, `env` 03.9    | None                                                                                                  |
|  [07]   | The vendor a value belongs to, for "the vendors of this backend"         | SHAPE:157                 | None: a tag names a builder, not a vendor                                                             |
|  [08]   | A member as a value apart from its request builder                       | SHAPE:122, 124            | None: `postgres` is one name in module `zirbana`                                                      |
|  [09]   | Uniqueness of a builder name within a module and of a tag within a field | DESIGN:1258               | Neither is checked                                                                                    |
|  [10]   | One builder that accepts two shapes (section 03.3)                       | SHAPE:94, 121, 123        | A builder makes one shape                                                                             |
|  [11]   | A per-language spelling of a vendor (`GitHub`)                           | SHAPE:595                 | Case is derived by `heck` from the description's word                                                 |
|  [12]   | A setting value turned into its key, for `env` of a source               | SHAPE:206, `app.rs:94`    | None: the generated type takes text                                                                   |

## [07]-[PEERS]

How six peers give a consumer per-vendor and per-resource modules from one schema, and what their schema holds per option. Each read at its newest tag on 2026-11-24: `pulumi/pulumi@v3.277.0` (2026-11-18), `pulumi/pulumi-dotnet@v3.120.1` (2026-11-23), `pulumi/pulumi-hcloud@v1.43.4` (2026-10-31), `hashicorp/terraform-cdk@v0.21.0` (2025-06-04, archived on 2025-12-10), `hashicorp/terraform@v1.17.2` (2026-11-11), `alchemy-run/alchemy@v2.0.0-beta.87` (2026-11-12), `sst/sst@v4.17.2` (2026-10-08), `microsoft/aspire@v17.0.0` (2026-11-18), `dagger/dagger@v1.0.0-beta.28` (a tag of 2026-11-17 with no release) and `dagger/dagger@v0.21.12` (2026-11-17, the newest release).

### [07.1]-[PULUMI]

| [INDEX] | [CONCERN]                    | [FACT]                                                                                                                                                                                                                 | [CITATION]                                                                                                  |
| :-----: | :--------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------- |
|  [01]   | Package schema               | `name`, `version`, `namespace`, `meta.moduleFormat`, `language`, `config`, `types`, `provider`, `resources`, `functions`, `parameterization`                                                                           | `pkg/codegen/schema/schema.go:2393-2455`, `pulumi.json:8-212`                                               |
|  [02]   | Token                        | `pkg:module:Member`, the module part optional, read by a `moduleFormat` regex whose default is `(.*)`, `index` mapping to the root                                                                                     | `pulumi.json:78-79, 215-219`, `schema.go:959, 971-990`                                                      |
|  [03]   | Property                     | `type` or `$ref`, `items`, `oneOf` with `discriminator`, `plain`, `description` in Markdown, `const`, `default`, `defaultInfo`, `deprecationMessage`, `language`, `secret`, `replaceOnChanges`, `willReplaceOnChanges` | `schema.go:1752-1818`, `pulumi.json:394-441`                                                                |
|  [04]   | Enum                         | `type` and `enum` values, each `value`, `name`, `description`, `deprecationMessage`                                                                                                                                    | `pulumi.json:529-567`, `schema.go:1850-1862`                                                                |
|  [05]   | Open enum                    | No flag: a `oneOf` of `string` and an enum `$ref`                                                                                                                                                                      | `pkg/testing/pulumi-test-language/providers/union_provider.go:90-91`                                        |
|  [06]   | Open enum, TypeScript        | `pulumi.Input<string \| enums.X>`, closed enums as `const` object `as const` with a type of its values                                                                                                                 | `pkg/codegen/nodejs/gen.go:281-293, 2057-2086`                                                              |
|  [07]   | Open enum, Python            | `Union[str, 'X']` as input, `str` as output, closed enums as `class X(str, Enum)`                                                                                                                                      | `pkg/codegen/python/gen.go:2953-2986, 2402`                                                                 |
|  [08]   | Open enum, C#                | `InputUnion<string, X>`, `object` past two members, closed enums as a `readonly struct` with static members                                                                                                            | `pulumi-dotnet@v3.120.1:pulumi-language-dotnet/codegen/gen.go:337-369, 1907-1935`                           |
|  [09]   | Module, TypeScript           | One folder per module, re-exported as `import * as <mod> from "./<mod>"`, renamed by `language.nodejs.moduleToPackage`                                                                                                 | `pkg/codegen/nodejs/gen.go:2125-2134, 2378, 2866-2869`                                                      |
|  [10]   | Module, Python               | `pulumi_<name>.<module>`, renamed by `language.python.moduleNameOverrides`                                                                                                                                             | `pkg/codegen/python/gen.go:411-440, 3078-3085`                                                              |
|  [11]   | Module, C#                   | `Pulumi.<Pkg>.<Module>`, spelled by `language.csharp.namespaces` (`"hcloud": "HCloud"`)                                                                                                                                | `pulumi-dotnet@v3.120.1:.../codegen/gen.go:126-144, 173-178`, `pulumi-hcloud@v1.43.4:.../schema.json:20-22` |
|  [12]   | New resource                 | A provider's own CI runs `pulumi package gen-sdk` and publishes its SDK apart from the engine, which it names as `^3.142.0`                                                                                            | `pkg/codegen/sdks.md:4-20`, `pulumi-hcloud@v1.43.4:sdk/nodejs/package.json:16, 23-26`                       |
|  [13]   | Local SDK                    | `pulumi package add` generates an SDK in a consumer's project from a plugin's schema                                                                                                                                   | `pkg/cmd/pulumi/packagecmd/package_add.go:53-98`                                                            |
|  [14]   | Option under a configuration | No property field marks it; `language` is free-form and `overlaySupportedLanguages` names languages                                                                                                                    | `schema.go:1794-1818`, `pulumi.json:519, 694`                                                               |

- Pulumi moved its .NET generator out of `pulumi/pulumi` on 2026-04-01, commit `0a0aff442a`, into `pulumi/pulumi-dotnet`
- `moduleToPackage` and `moduleNameOverrides` exist in the Go importer structs alone, not in `pulumi.json` (`pkg/codegen/nodejs/importer.go:32-56`, `python/importer.go:37-67`)

### [07.2]-[TERRAFORM_CDK]

| [INDEX] | [CONCERN]                    | [FACT]                                                                                                                                                                     | [CITATION]                                                                                                       |
| :-----: | :--------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------------- |
|  [01]   | Standing                     | Archived, its README stating it "will sunset and be archived on December 10, 2025"                                                                                         | `README.md`, commit `a0c56138e2`                                                                                 |
|  [02]   | Input                        | `cdktf get` runs `terraform providers schema -json` and writes `.gen`                                                                                                      | `packages/@cdktf/provider-schema/src/provider-schema.ts:194-214`, `commons/src/config.ts:34`                     |
|  [03]   | Layout                       | `providers/<provider>/<resource>/index.ts`, the provider's prefix stripped, and `export * as <camel(dir)>` per resource                                                    | `provider-generator/lib/get/generator/resource-parser.ts:68-78, 131-139`, `provider-generator.ts:247-258`        |
|  [04]   | Other languages              | Python, C#, Java, Go compiled from the generated TypeScript by jsii                                                                                                        | `lib/get/constructs-maker.ts:24-25, 96-170`                                                                      |
|  [05]   | Attribute                    | `readonly name?: type`, `?` where optional, doc comment of the provider's `description` and a registry link                                                                | `models/attribute-model.ts:87-90`, `emitter/struct-emitter.ts:52-70`                                             |
|  [06]   | Not read                     | `sensitive` and `deprecated`: "we currently don't handle any deprecated ones at all"                                                                                       | `resource-parser.ts:96-97`                                                                                       |
|  [07]   | Prebuilt packages            | Track a provider range, "explicitly not tracking the Terraform provider version 1:1", archived with publishing stopped on 2025-12-10                                       | `cdktf/cdktf-provider-project@v0.7.23:src/readme.ts:160-168`, `cdktf/cdktf-provider-aws@v21.22.1:README.md:2-6`  |
|  [08]   | Provider schema              | Per attribute `type`, `nested_type`, `description`, `description_kind`, `deprecated`, `deprecation_message`, `required`, `optional`, `computed`, `sensitive`, `write_only` | `terraform@v1.17.2:internal/command/jsonprovider/attribute.go:13-25`, `opentofu@v1.13.10:.../attribute.go:15-31` |
|  [09]   | Option under a configuration | No attribute field marks it in either schema                                                                                                                               | Same                                                                                                             |

### [07.3]-[ALCHEMY]

| [INDEX] | [CONCERN]           | [FACT]                                                                                                                                                  | [CITATION]                                                                                              |
| :-----: | :------------------ | :------------------------------------------------------------------------------------------------------------------------------------------------------ | :------------------------------------------------------------------------------------------------------ |
|  [01]   | Package per vendor  | `@alchemy.run/hetzner`, `@alchemy.run/cloudflare`, each with `"."` and `"./*"` exports, Cloudflare with one subpath per product area                    | `packages/hetzner/package.json:2, 28-34`, `packages/cloudflare/package.json:2, 30-60`                   |
|  [02]   | One version         | Every package states `2.0.0-beta.87`, and the release script fails on any other                                                                         | `scripts/release/prepare.ts:1-5`                                                                        |
|  [03]   | Discovery           | A vendor package declares `"alchemy": { "contributes": [...] }`, read from a project's dependencies at each CLI start                                   | `packages/hetzner/package.json:91-95`, `packages/alchemy/src/Contributions.ts:24-41`                    |
|  [04]   | Consumer            | `import * as Hetzner from "@alchemy.run/hetzner"`, then `Hetzner.Server("box", {...})`                                                                  | `examples/hetzner-server/alchemy.run.ts:1, 20-25`                                                       |
|  [05]   | Resource            | A constructor value, `export const Server = Resource<Server>("Hetzner.Server")`                                                                         | `packages/hetzner/src/Server.ts:354`                                                                    |
|  [06]   | Props               | JSDoc per field with `@default`, plans and locations as plain `string` with examples in prose, closed unions in a declared namespace                    | `Server.ts:82-182`, `packages/cloudflare/src/R2/Bucket.ts:188-289, 673-675`                             |
|  [07]   | Generated layer     | Vendor clients generated from each vendor's OpenAPI through Smithy in `alchemy-run/distilled`, enums as `X \| (string & {})`; resources written by hand | `alchemy-run/distilled@7633554:packages/hetzner/scripts/convert.ts:2-28`, `src/services/servers.ts:879` |
|  [08]   | Option under a mode | Stated in prose in the prop's JSDoc, refused before anything is created by a tagged error (`LocalUploadsUnsupported`)                                   | `Bucket.ts:259-260, 1390-1397, 1758-1762`                                                               |

### [07.4]-[SST]

| [INDEX] | [CONCERN]                    | [FACT]                                                                                                                                                   | [CITATION]                                                                      |
| :-----: | :--------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------ |
|  [01]   | Namespace per vendor         | `export * as aws`, `export * as cloudflare`, `export * as vercel`, each re-exporting component classes                                                   | `platform/src/components/index.ts:1-3`, `aws/index.ts:22`                       |
|  [02]   | Consumer                     | `sst.aws.Function` as a global of `sst.config.ts`, no import, declared by `export import sst = _sst`                                                     | `platform/src/global.d.ts:28, 70-72`, `pkg/project/run.go:159-174`              |
|  [03]   | Release                      | Component source is embedded in the CLI and copied to `.sst/platform`, so components version with SST                                                    | `platform/platform.go:16`, `pkg/project/path/path.go:5-10`                      |
|  [04]   | Added provider               | `sst add` installs a Pulumi provider's npm `latest` apart from the SST release, edits `providers` in `sst.config.ts`, writes `.sst/platform/config.d.ts` | `cmd/sst/main.go:519-645`, `pkg/project/install.go:61-90, 138-181, 275-283`     |
|  [05]   | Args                         | JSDoc per field with `@default` and `@example`, closed unions inside `Input<...>`, `transform` hooks over the underlying resources                       | `aws/function.ts:257-1528, 354-378, 1501-1519`                                  |
|  [06]   | Option under a configuration | Stated in JSDoc prose, refused by `VisibleError` once values resolve (`Provisioned concurrency requires function versioning`)                            | `function.ts:1278, 2904-2907`                                                   |
|  [07]   | Typed outputs                | After deploy, `sst-env.d.ts` declares `Resource` from resolved values, and `sst.pyi` for Python                                                          | `pkg/types/typescript/typescript.go:63-188`, `pkg/types/python/python.go:18-40` |

### [07.5]-[ASPIRE]

| [INDEX] | [CONCERN]            | [FACT]                                                                                                                                                    | [CITATION]                                                                                                                     |
| :-----: | :------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Package per kind     | One NuGet package per resource kind or vendor, `Aspire.Hosting.PostgreSQL` beside `Aspire.Hosting.Azure.PostgreSQL`, each naming the core alone           | `src/Aspire.Hosting.PostgreSQL/Aspire.Hosting.PostgreSQL.csproj:22-24`                                                         |
|  [02]   | One version          | Every package versions from `eng/Versions.props`, 43 of them as previews of that same version                                                             | `eng/Versions.props:4-8, 21-22`                                                                                                |
|  [03]   | Adding one           | `aspire add` writes `#:package` into a one-file AppHost, or a `packages` entry of `aspire.config.json` for another language                               | `src/Aspire.Cli/DotNet/DotNetCliRunner.cs:1317-1345`, `Projects/GuestAppHostProject.cs:1823-1849`                              |
|  [04]   | Options              | Extension methods in `namespace Aspire.Hosting`, completing with no `using`: `AddPostgres(name, userName, password, port)`, `WithDataVolume`              | `src/Aspire.Hosting.PostgreSQL/PostgresBuilderExtensions.cs:18, 50-54, 531`                                                    |
|  [05]   | Hosted form          | A separate resource type and factory, `AddAzurePostgresFlexibleServer`, not derived from `PostgresServerResource`                                         | `src/Aspire.Hosting.Azure.PostgreSQL/AzurePostgresExtensions.cs:142-143`, `AzurePostgresFlexibleServerResource.cs:21-22`       |
|  [06]   | Option of one form   | Refused by the compiler: `WithPasswordAuthentication` exists on the Azure builder alone, `WithDataVolume` on the container builder alone                  | `AzurePostgresExtensions.cs:300-303`, `PostgresBuilderExtensions.cs:531`                                                       |
|  [07]   | Form switch          | `RunAsContainer(configureContainer)` swaps the Azure resource for `AddPostgres` in run mode; the older `PublishAsAzurePostgresFlexibleServer` is obsolete | `AzurePostgresExtensions.cs:100-112, 219-246`                                                                                  |
|  [08]   | Other languages      | TypeScript, Python, Go, Java, Rust AppHost SDKs generated into `.aspire/modules/` from `[AspireExport]` attributes, over JSON-RPC to a .NET server        | `src/Aspire.Hosting/Ats/AspireExportAttribute.cs:16-27, 83-87`, `src/Aspire.Hosting.CodeGeneration.TypeScript/README.md:16-39` |
|  [09]   | Generated TypeScript | A builder class per resource type, so a method attaches to its target type alone, enums as `export enum`, options as `...Options` interfaces              | `AtsTypeScriptCodeGenerator.cs:85-89, 657-666, 750-773, 1024-1040`                                                             |
|  [10]   | Exports in review    | Each package commits a text dump of its exports, `addPostgres(name: string, ...)`                                                                         | `src/Aspire.Hosting.PostgreSQL/api/Aspire.Hosting.PostgreSQL.ats.txt:1-33`                                                     |
|  [11]   | Manifest             | Generic types, `container.v0`, `value.v0`, `azure.bicep.v0`, and no PostgreSQL type, though the spec still shows `postgres.v1`                            | `src/Aspire.Hosting/Publishing/ManifestPublishingContext.cs:226-405`, `docs/specs/manifest-spec.md:47-53`                      |

### [07.6]-[DAGGER]

| [INDEX] | [CONCERN]        | [FACT]                                                                                                                                     | [CITATION]                                                                                                                                     |
| :-----: | :--------------- | :----------------------------------------------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Input            | GraphQL introspection JSON, read by generators for Go and TypeScript in Go and for Python in Python                                        | `cmd/codegen/codegen.go:42-50`, `sdk/python/codegen/src/codegen/generator.py`                                                                  |
|  [02]   | TypeScript field | Optional arguments as `XxxOpts` with JSDoc from the GraphQL description, `@deprecated`, and no default printed                             | `sdk/typescript/src/api/client.gen.ts:713, 1267-1282`                                                                                          |
|  [03]   | Python field     | Defaults printed (`protocol: NetworkProtocol \| None = NetworkProtocol.TCP`), deprecation as a docstring and a runtime warning             | `sdk/python/src/dagger/client/gen.py:3650-3666, 4868-4875`                                                                                     |
|  [04]   | Enum             | TypeScript `export enum`, Python `class X(Enum)`, Go `type X string`; the engine refuses an unknown member at run time                     | `client.gen.ts:3471-3483`, `gen.py:338-343`, `dagql/types.go:1897-1907`                                                                        |
|  [05]   | Vendor module    | `dagger install <ref>` pins another module by `source` and `pin`, apart from the engine version                                            | `v0.21.12:cmd/dagger/module.go:402-407`, `core/modules/config.go:54, 197-209`                                                                  |
|  [06]   | Generated into   | The consumer's project: `sdk/src/api/client.gen.ts`, `sdk/src/dagger/client/gen.py` with bindings of every dependency, at `dagger develop` | `v0.21.12:core/sdk.go:43-48`, `sdk/typescript/runtime/lib_generator.go:96-99`                                                                  |
|  [07]   | Version 1 beta   | Installs into a workspace `dagger.toml`, generates at `dagger generate`, one package per dependency with its description as doc comment    | `internal/cmd/dagger/module.go:177-189`, `generators.go:43-44`, `.dagger/modules/docs-dev/internal/dagger/clients/cli-dev/cli-dev.gen.go:1-13` |

- Aspire is the one peer read whose type checker refuses an option of the wrong form, because each form is its own resource type a writer names where the option is written

- Pulumi, Terraform, and OpenTofu schemas hold no mark of an option supported under one configuration alone, and Alchemy and SST state such an option in doc prose and refuse it at deploy, before anything is created
- Every peer read gives a vendor a module or namespace of its own: Pulumi a package per provider and a submodule per module, CDKTF a folder per provider and resource, Alchemy and Aspire a package per vendor, SST a namespace per vendor, Dagger a package per dependency
- A vendor reaches a consumer apart from the engine's release in Pulumi, CDKTF, Dagger, and SST's added providers, and with the core's release in Alchemy and Aspire (one version) and SST's own components (embedded)

## [08]-[ARRANGEMENTS]

What a consumer can observe under each arrangement of the Rust side. The rows hold every arrangement this question names: every shape in `types`; shapes in `catalog` and `providers` with a generated document type; shapes in `catalog` and `providers` with a document type parameterized by them; and a registry of vendors and members at run time.

| [INDEX] | [OBSERVABLE]            | [ALL_IN_TYPES]                                | [GENERATED_DOCUMENT]                         | [PARAMETERIZED_DOCUMENT]    | [RUN_TIME_REGISTRY]                                                                 |
| :-----: | :---------------------- | :-------------------------------------------- | :------------------------------------------- | :-------------------------- | :---------------------------------------------------------------------------------- |
|  [01]   | Modules and builders    | From the description                          | Same                                         | Same                        | Same where `xtask` enumerates the registry, else no vendor builder                  |
|  [02]   | Document                | Tag and fields as stated                      | Same                                         | Same, root title `Document` | Same                                                                                |
|  [03]   | Shape refusal path      | `<field>.<tag>.<inner>`                       | Same                                         | Same                        | Same where each entry decodes inside the tracked deserializer, else the field alone |
|  [04]   | Unknown tag text        | Serde's list of the enum's words              | Same                                         | Same                        | The registry's own text                                                             |
|  [05]   | Two vendors, one tag    | Unreachable pattern, refused by the gate      | Same                                         | Same within one enum        | Found at registration or by a test                                                  |
|  [06]   | Planning refusal text   | A variant of `Refusal` naming a typed subject | Subject as text where `types` cannot name it | Same as generated           | Subject as text                                                                     |
|  [07]   | Editor completion       | From the description                          | Same                                         | Same                        | Same as row [01]                                                                    |
|  [08]   | Release of a new vendor | The release that adds it                      | Same                                         | Same                        | Same                                                                                |

- Row [01]: every arrangement feeds one description, `schema_for!(Document)` (`xtask/src/lib.rs:58`), and the generators read that description alone (ARCH:465), so the modules, builder names, signatures, and doc comments a consumer sees are what the description holds, wherever a type sits
- Row [02]: a document is what a definition prints (BRIEF:234, SHAPE:589), and a tag is a builder's name (DESIGN:1258), so no crate layout reaches it
- Row [02]: `schemars` 1.2.3 names a generic type by its own name (section 03.2), so `Document<V>` keeps the title the generators print as the root type
- Row [03]: the path is kept by `serde_path_to_error` over one deserializer (`document.rs:51-53`); a registry that first decodes a `serde_json::Value` and then decodes it again by its tag starts a second deserializer, whose path begins at that value unless the code joins the two
- Row [05]: two variants of one serde enum renamed to one word compile to a match with an unreachable arm, and `warnings` at deny (STANDARD:12) fails the build: `serde_derive` 1.0.229 on rustc 1.102.0-nightly of 2026-11-22, scratch crate
- Row [06]: `types` names no `catalog` or `providers` type (ARCH:439-442), so a `Refusal` of `types` holds a member, form, or vendor as text unless the type sits in `types` (STANDARD:182 records the open item); the words a writer reads can be equal either way
- Row [08]: builders are generated and committed per release (BRIEF:249), one version serves every package (BRIEF:227), vendor integrations belong to the product (BRIEF:110, 211), and an engine refuses a document of any other release (DESIGN:1250), so no arrangement brings a vendor to a consumer outside a release of `zirbana`
- A vendor outside a release is the arrangement of Pulumi, CDKTF, Dagger, and SST's added providers (section 07), where a package of the vendor's own is generated and versioned apart; BRIEF:110 and BRIEF:249 exclude it

## [09]-[UNVERIFIED]

- Unverified: whether R2 is a form of RustFS, of SeaweedFS, or of object storage, which no line states; settled by a decision on the forms of a member (DESIGN:262)
- Unverified: whether `typetag` keeps `serde_path_to_error`'s path through an externally tagged trait object, settled by decoding `{"x":{"server":{"size":0}}}` through `typetag` 0.2 under `serde_path_to_error`
- Unverified: whether VS Code's Python extension (Pylance) completes the words of `Literal[...] | str`, as Pyright 1.1.414's server does, settled by one completion request against Pylance
- Unverified: whether ty plans literal completion inside a union with `str`, settled by an issue search of `astral-sh/ty` for "literal completion union str"
- Unverified: C# completion was not measured, only compilation; whether Roslyn's language server on .NET 11 completes `Hetzner.`, `Server`, and the constants of `Hetzner.Sizes` at a `string` parameter is settled by one completion request each
- Unverified: GitLab's repository resource name at its newest provider release, settled by `gitlab.com/gitlab-org/terraform-provider-gitlab` at its newest tag
- Unverified: whether RustFS has a setting that turns its console on or off, which section 02.2 names for illustration, settled by RustFS's configuration reference at its newest release
- Unverified: whether Pulumi replaces the committed placeholder version `1.0.0-alpha.0+dev` of a provider SDK at publish, settled by `curl -s https://registry.npmjs.org/@pulumi%2fhcloud | jq '.versions["1.43.4"].pulumi'`
- Unverified: what SchemaStore's `aspire-8.0.json` holds per resource type, settled by `curl -s https://json.schemastore.org/aspire-8.0.json | jq '.definitions | keys'`
