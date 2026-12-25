# [DEFINITION]

One executable project produces a versioned document and source positions. Resolution binds its app requests to services in one environment. The generated app interface follows the requests.

Write `backend.ts` or `backend.py`, or construct a document with the Rust library. The [product shape](../SHAPE.md) shows the current builders. [Zirbana.Engine](../../sdks/dotnet/Zirbana.Engine/) runs the engine from .NET. [Planned definition hosts](../ROADMAP.md) add a C# file-based app with caller attributes and a named Rust target with caller tracking alongside typed outputs.

## [01]-[EVALUATION]

| [INDEX] | [LANGUAGE] | [PROJECT_VALUE] | [SOURCE_POSITION] |
| :-----: | :--------- | :-------------- | :---------------- |
|  [01]   | TypeScript | Default export  | V8 call site      |
|  [02]   | Python     | `project` value | Argument or key   |

Projects compose ordinary modules under one entry point. Discovery reports every candidate when the directory supplies competing entry points. Each host runs in the project directory with its toolchain and writes a document and source positions to the supplied output directory. Compiler errors and user logs stay separate from the document. Python points at the line of the argument or literal key at fault, TypeScript at the call that holds it. Container-only and daemon-only definitions use the same entry point.

Rust publishes one JSON Schema. Schema annotations describe builder names, positional arguments and variants. Builders leave out an omitted option and keep an empty collection. Evaluation refuses an uncalled builder and any other value JSON cannot hold, in TypeScript an undefined variable or an unawaited promise as well. It names the path and the line of each. An error raised in a builder shows the frames of the project alone. Constant defaults belong to the model. Platform and supplier defaults belong to resolution. Definition identity excludes diagnostic positions and host-specific absolute paths.

## [02]-[IDENTITY]

Declarations and recorded parts each have one address: `<kind>:<name>` parts from owner to part, joined by `/`. Plans, reports, records and references write the same text. Display names, supplier names and output hostnames can change independently.

| [INDEX] | [SUBJECT]            | [ADDRESS]                                                                 |
| :-----: | :------------------- | :------------------------------------------------------------------------ |
|  [01]   | App and its process  | `app:shop`, `app:shop/process:web`                                        |
|  [02]   | App's own request    | `app:shop/database:db`, `app:shop/cache:sessions`, `app:shop/queue:email` |
|  [03]   | Shared request       | `bucket:media`, `queue:orders`                                            |
|  [04]   | Machine parts        | `machine:web`, `disk:data`, `snapshot:before`, `address:edge`             |
|  [05]   | Network and its part | `network:main`, `network:main/subnet:10.0.1.0/24`                         |
|  [06]   | Service and workload | `instance:primary`, `container:search`, `daemon:agent`                    |
|  [07]   | Domain               | `zone:example.com`, `route:shop.example.com`                              |
|  [08]   | Environment          | `environment:production`                                                  |

- Unnamed requests take their app and key. Named buckets and queues share one address across apps
- Address parts sort and compare by kind. `Address::contains` holds for an address and everything below it
- Resolution derives supplier names within the selected API's rules and detects collisions after normalization and truncation

Declarations that own a native object or data accept the same options:

| [INDEX] | [OPTION]   | [VALUE]           | [EFFECT]                                                             |
| :-----: | :--------- | :---------------- | :------------------------------------------------------------------- |
|  [01]   | `aliases`  | Former addresses  | Moves recorded identity and everything below it to the new address   |
|  [02]   | `protect`  | `true` or `false` | Refuses disposal after the declaration is gone, until set to `false` |
|  [03]   | `existing` | Native ID         | Reads the object and leaves its management alone                     |
|  [04]   | `adopt`    | Native ID         | Takes over management of the object as declared                      |

```ts
const orders = app('orders', node('./orders'), {
    aliases: ['app:shop'],
    resources: { db: postgres({ aliases: ['app:shop/database:main'], protect: true }) },
});

const production = environment(
    'production',
    machine('web', digitalocean.droplet({ region: 'fra1', size: 's-1vcpu-1gb' }), { adopt: '481516234' }),
    override(orders, { resources: { db: { existing: 'orders' } } }),
);
```

In TypeScript, `override` knows its app. The editor completes the app's setting and resource keys, and the type checker refuses any other key or a setting of another type.

Compilation refuses a former address claimed by more than one declaration, an alias of a live declaration and an alias of another kind. `override` selects the native object of an app request in one environment. An environment can state `existing` or `adopt` for a declaration, never both.

Aliases take effect in the first apply that reads them. One write moves what the former address holds, and everything below it. The object keeps its native ID, name and data. An app keeps serving and keeps its releases. The plan lists each move. A second apply changes nothing, and the alias can then go. A cache starts empty under its new name. `rollback` refuses a release from before the rename of a request.

`protect` covers the declaration and everything below it. The plan refuses a replacement of a protected object. `apply` and `destroy` keep one whose declaration is gone and name it. Declare it again with `protect: false` and apply that before it can go.

Data outlasts the last app that uses it. Removing a database, key-value store or bucket from the definition leaves the data and its credentials. The plan lists them. `zirbana destroy production --delete app:shop/database:db` disposes of one. That drops the database and its roles. When the definition no longer declares its server, the volume goes with the last data on it.

`existing` records which object a declaration names and never changes or removes it. The plan refuses one that differs from the declaration, such as a smaller disk or an address on another machine. Subnets and databases can be created inside an existing network or server. Once the declaration is gone, the next apply forgets the object. Declaring `existing` for an object the engine manages lets go of it.

`adopt` marks the object with its request where the supplier has a mark, then applies the declaration. An object another project marked is refused. `destroy` keeps an adopted object until `--delete` names it. A declaration that moves to another native ID is refused while the first object is recorded.

Before a first `existing` or `adopt` in an account, the plan lists what that account holds in the location. Each object is printed with its owner, the fields an owner manages and each field of the declaration that would change or conflict. Machines, disks, snapshots, images, addresses, networks, subnets, DNS zones and managed servers are listed. A later plan reads the declared objects alone.

In an `override`, the native ID is the name of a database or bucket on the server that serves the app. `existing` gives the app its own login with access to the tables that exist at each apply. Its schema, extensions and settings stay as they are, and queues need `adopt`. `adopt` takes over a database with its tables, applies the declared schema to it and gives the login of the same name a new password.

Names follow the shared model's DNS label grammar. App keys follow the environment variable rules of every generated language, and readers spell a key that a language reserves as `class_`, `r#type` or `self_`. Checks include keys that become the same variable or property. A key that every .NET or JavaScript object already holds, such as `toString`, is refused for that language, as are whole numbers past 9007199254740991 in a JavaScript app.

## [03]-[REFERENCES]

Builders accept a declaration wherever another refers to it and write its address. An app passed where a process belongs selects its only process, and an app with more reports the choices. A request repeated under other keys of its app needs a key as text.

Each `resources` entry holds a request or another app's process. `resources: { catalog: api }` supplies the URL of `api`. The [planned operation graph](releases.md) extends references to typed outputs. Consumers wait for producer results. Resolution orders references and reports cycles with source positions. Plans retain expressions and expected types for unresolved outputs. Interpolation preserves identity and sensitivity in each language.

- Resolve process addresses for the caller's host, remote machine or cluster
- External outputs name the project, environment and recorded revision. Retaining the dependency prevents disposal while a consumer uses it
- Use public outputs in builds. Resolve secret outputs at runtime, including text expressions that interpolate them
- Grant only declared access. Queue senders, receivers and database readers receive distinct credentials

## [04]-[DIAGNOSTICS]

| [INDEX] | [STAGE]    | [REPORTS]                                               |
| :-----: | :--------- | :------------------------------------------------------ |
|  [01]   | Evaluation | Entry point and language error with source output       |
|  [02]   | Decode     | First malformed value with its path and source position |
|  [03]   | Compile    | Independent declaration faults with related positions   |
|  [04]   | Resolve    | Missing references, unsupported options and collisions  |
|  [05]   | Observe    | Supplier, account, operation and incomplete evidence    |

Supplier errors retain their request identity. Unknown observations block conclusions that depend on them. Text, JSON, automation clients and MCP report the same logical address and outcome. An operator request identifying more than one target reports the candidates.

## [05]-[STORES]

`state` on the backend and `backups(store)` in an environment take the same store builders. `registry` names the repository that receives [built images](builds.md#04-delivery), such as `ghcr.io/acme/shop`, and an environment can state its own. Sign in with `docker login`, or state its credential in `DOCKER_AUTH_CONFIG`. Credentials come from the environment, under a prefix the store's `credential` can change.

- Amazon S3, Google Cloud and Azure fall back to the login of the computer when no credential variable is set
- `AZURE_ACCESS_TOKEN` must be issued for `https://storage.azure.com`. The other Azure credentials request that token themselves
- `postgresStore` takes its password from `PGPASSWORD` and creates the table `state_records` on first use
- Without `region`, `aws.s3` takes the region of the AWS configuration, then of the bucket

| [INDEX] | [STORE]          | [STATE]                              | [BACKUPS]         |
| :-----: | :--------------- | :----------------------------------- | :---------------- |
|  [01]   | `aws.s3`         | Available                            | Available         |
|  [02]   | `cloudflare.r2`  | Available                            | Available         |
|  [03]   | `s3Compatible`   | With conditional writes              | Available         |
|  [04]   | `backblaze.b2`   | Refused, it lacks conditional writes | Available         |
|  [05]   | `google.storage` | Available                            | Available         |
|  [06]   | `azure.blob`     | Available                            | Available         |
|  [07]   | `postgresStore`  | Available                            | Refused, no files |

## [06]-[APP_ACCESS]

Read variables directly or import generated readers. A database under `resources.db` supplies `ZIRBANA_DB_POOL_URL` for pooled connections. App setting `profile` supplies `ZIRBANA_PROFILE`. In `node('./web', { env: { BUILD_PROFILE: 'profile' } })`, the build receives `BUILD_PROFILE` from that plain setting. In a Python package named `shop`, import a reader with `from shop.app_resources import get_db`. An app without a package, such as one `main.py`, imports `app_resources` itself. Where a project holds more than one package and none has its name, the first by name takes the file, and `module-name` of `tool.uv.build-backend` chooses another.

| [INDEX] | [LANGUAGE] | [GENERATED_FILE]                               | [LOCATION]             |
| :-----: | :--------- | :--------------------------------------------- | :--------------------- |
|  [01]   | Node       | `zirbana/resources.ts` (`resources.js` for JS) | Compiler root          |
|  [02]   | Python     | `app_resources/__init__.py`                    | Importable app package |
|  [03]   | C#         | `zirbana/Zirbana.g.cs`                         | Compile items of app   |
|  [04]   | Rust       | `resources/mod.rs`                             | Beside target source   |

Node projects with `jsconfig.json` alone and static `files(...)` apps emit `zirbana/resources.js`. Generation follows inherited projects and workspaces and leaves app-owned files alone. Where a Node app holds more than one project, `tsconfig.json` decides, then the order of its `references`. Reading a single resource reports the missing or malformed fields of that resource. Loading all resources collects every such fault.

- TypeScript uses `getDb()` and Python uses `get_db()`. Both expose `resources()` to load the full set
- Rust uses `resources::DB.read()?` or `resources::RESOURCES.read()?`. Use `read_from` to supply another source
- C# uses `Resources.Db.Read()` or `Resources.Load()`. Pass a lookup to read values from application configuration

Rust and C# apps that depend on [zirbana-resources](../../crates/definition/resources/) or [Zirbana](../../sdks/dotnet/Zirbana/) use those shared types. Other apps receive a file that holds the types they use and the code that reads them. A printed record shows `<hidden>` for each credential, in the JSON and inspection output of Node, in the `repr` of Python, in `Debug` of Rust and in `ToString` of C#. Drivers receive the actual values. Custom serializers can expose them.

Each generated file sits beside a `.gitignore` that leaves it out of the repository. A team that checks the file in deletes the `.gitignore`, and generation leaves it deleted. So does a team that builds its own wheel with Poetry, which leaves ignored files out. Images built by the engine always hold the file.

Use text, numbers and booleans for plain app settings and `secret()` for runtime values from the selected secret store. Readers return a number or a boolean for a setting declared as one, and an environment overrides it with the same type. The text `"secret"` stays literal. Browser code in a file app calls `await loadResources()` to read public settings from the file server.

Builds receive the same generated interface as the checkout, without environment values. [Named PostgreSQL statements](postgresql.md) travel with the app that declared them. A binding that would publish credentials fails before publication.
