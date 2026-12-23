# [DEFINITION]

Programs in TypeScript, Python, C# and Rust print one JSON document. The engine checks it, resolves it for an environment and writes the types app code reads.

## [01]-[HOSTS]

| [INDEX] | [FILE]                 | [RUN_AS]                                           | [PROJECT_IS]           | [LINES_FROM]         |
| :-----: | :--------------------- | :------------------------------------------------- | :--------------------- | :------------------- |
|  [01]   | `project.ts`           | `node --eval 'await import("zirbana/evaluation")'` | Default export         | `getCallSites`       |
|  [02]   | `project.py`           | `python3 -m zirbana.evaluation`                    | One module-level value | Caller's frame       |
|  [03]   | `project.cs`           | `dotnet run project.cs`                            | `RunAsync` receiver    | `[CallerLineNumber]` |
|  [04]   | Cargo target `project` | `cargo run --example project`                      | `run` receiver         | `#[track_caller]`    |

- Definitions run under the runtime on `PATH`, without `NODE_OPTIONS`, `PYTHONSAFEPATH` and `PYTHONINSPECT`
- Evaluators write `document.json` and `positions.json` into a folder the engine names by argument, and the engine reads both after exit status 0
- Output a definition prints reaches the engine's standard error
- Cargo target is an example or a binary, as `cargo metadata` reports
- C# and Rust definitions started by a person take engine commands (`dotnet run project.cs -- plan production`)
- Folders holding project files of more than one language are refused, naming each file

## [02]-[DOCUMENT]

```json
{
    "project": "studio",
    "resources": { "orders": { "postgres": { "schema": "./sql" } } },
    "apps": {
        "api": {
            "source": { "node": { "folder": "./apps/api" } },
            "resources": { "orders": { "resource": "orders" } },
            "env": { "LOG_LEVEL": "info", "STRIPE_KEY": { "secret": {} } }
        }
    }
}
```

- Documents hold what the writer stated. Constant defaults come from the type, and defaults depending on a place come from resolution
- Values with variants hold one key, the builder's name. Unknown and repeated keys are refused at their path
- Named things have the identity `<kind>:<name>`. Unnamed resources belong to their app as `<app>.<key>`
- Names are a lowercase letter, then lowercase letters, digits and single inner hyphens, at most 63 characters (RFC 1035 labels)
- Names reserved by any supplier of a kind are refused at first use. `pg` is no app name, as PostgreSQL reserves roles beginning `pg_`
- Durations are text (`'1h 30m'`, `'PT30S'`) above zero in whole microseconds. Days are 24 hours, months and years are refused
- Sizes are bytes or text with an SI or IEC unit (`'50MB'`, `'8GiB'`), above zero
- Empty lists equal omitted ones, and are refused where omission means every member (`apps` of an environment)

## [03]-[REFERENCES]

```ts
const orders = postgres('orders', { schema: './sql' });
const api = app('api', node('./apps/api'), {
    resources: { orders },
    processes: { web: { port: 8080 } },
});
const shop = app('shop', node('./apps/shop', { output: 'dist', env: { VITE_API_URL: api.url } }), {
    resources: { api: api.processes.web },
    env: { WEBHOOK_URL: text`${api.url}/hooks` },
});
```

- References print as `{ "output": ["app:api", "url"] }`. Python joins text with a t-string, C# with an interpolated string and Rust with `text!`
- Each reference is one edge from the operation producing a value to the operation using it. Cycles are refused, naming each member
- Plans show an output no operation produced yet as `<address>.<field>`, typed
- Process references give the caller an address reachable from where it runs, on one machine, on another or in a cluster
- Projects use another project's values by importing its module, under a shared claim on that project's records
- Values held by more than one app take a name. An unnamed one is refused at each line holding it
- `receive(queue)` and `readOnly(db)` narrow what an app can do with a shared value, and its credentials hold those rights alone

## [04]-[REFUSALS]

```text
project.ts:14 app:shop resources.orders: `orders` has other options at apps/api/app.ts:3
project.ts:31 environment:production overrides[0]: app `api` has no process `wrok`
```

| [INDEX] | [STAGE]    | [READS]                               | [REPORTS]                                                   |
| :-----: | :--------- | :------------------------------------ | :---------------------------------------------------------- |
|  [01]   | Builder    | One call                              | Value no builder of that kind returned, by the runtime      |
|  [02]   | Decoding   | One value                             | First malformed value                                       |
|  [03]   | Checking   | Whole document                        | Every duplicate, missing name, cycle and conflicting option |
|  [04]   | Resolution | Document, environment, supplier facts | Every option a supplier lacks, collision of physical names  |
|  [05]   | Provider   | Region, size and other provider names | Provider's own message                                      |

Physical names join a project, environment, app and key. Resources reaching one physical name (`a-b.c` and `a-b-c` as buckets) are refused, naming each.

## [05]-[CHANGES]

| [INDEX] | [EDIT]                  | [EFFECT]                                                                       |
| :-----: | :---------------------- | :----------------------------------------------------------------------------- |
|  [01]   | Name changed, no alias  | Plan names the likely rename and the `aliases` line to add. Data stays         |
|  [02]   | `aliases: ['old']`      | Records move to the new address in one commit of state                         |
|  [03]   | Value removed           | Processes and grants go. Data is kept and listed until its removal is approved |
|  [04]   | `protect: true` removed | One apply clears protection. Removal waits for the next one                    |
|  [05]   | Service value replaced  | Plan shows a move, with its method, copied size and pause                      |
|  [06]   | Source language changed | Keys and variables stay, and types are written in the new language             |

## [06]-[APP_ACCESS]

Variables are `<KEY>_<PROPERTY>` in upper case with an underscore at each word boundary (`uploadBucket` gives `UPLOAD_BUCKET_ENDPOINT`).

- Each kind has one property list, and every supplier of it answers the whole list with values of one meaning
- Process references give `HOST`, `PORT` and `URL`
- `env` entries keep the exact name written, for images and frameworks reading their own. One equal to a property's variable is refused
- Changing `env` or a connection value replaces the processes reading it

Commands reading the definition write one typed file per app where its bytes differ, beside a `.gitignore` of `*`. A file lacking the generated header is never replaced.

| [INDEX] | [LANGUAGE] | [FILE]                                                | [READ_BY]                                            |
| :-----: | :--------- | :---------------------------------------------------- | :--------------------------------------------------- |
|  [01]   | TypeScript | `zirbana/resources.ts` under the compiler's `rootDir` | `import { resources } from './zirbana/resources.ts'` |
|  [02]   | Python     | `zirbana/__init__.py` in the built package            | `from web.zirbana import resources`                  |
|  [03]   | C#         | `zirbana/Zirbana.g.cs` beside the `.csproj`           | `Resources.Load()`                                   |
|  [04]   | Rust       | `resources/mod.rs` beside the crate root              | `mod resources;`                                     |

- Generated files import no package. `resources()` reads variables at its call and fails once, naming every missing or malformed one
- Records print no password, URL or key in their text and JSON forms. App code reads each as plain text
- C# records add keyword connection strings, as Npgsql refuses `postgresql://` URLs
- Keys any language reserves (`toJSON`, Python and Rust keywords, C# record members) are refused for every app
- Apps from `files` receive public values as one JSON object the file server answers. A secret there is refused
- Image builds receive the file, which holds no value of any environment
