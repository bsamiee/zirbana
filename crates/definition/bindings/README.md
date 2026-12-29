# [ZIRBANA_BINDINGS]

`zirbana-bindings` turns a JSON Schema into typed builder functions for TypeScript, Python, C# and Rust. A program calls them to write a record of that schema, and its type checker refuses a wrong one. Each builder returns a handle, which other builders take and which offers the values its object supplies. The keyword `x-builder` in the schema says which records get a function. `Annotation` of [`zirbana`](../project/README.md) writes it from a `schemars` attribute. The crate needs a nightly Rust toolchain.

```rust
use std::error::Error;

use schemars::{JsonSchema, schema_for};
use zirbana::schema::Annotation;
use zirbana_bindings::{Builders, Language};

#[derive(JsonSchema)]
#[schemars(transform = Annotation::Builder(vec!["name"]))]
struct Server {
    name: String,
    #[schemars(default)]
    ports: Vec<u16>,
}

fn main() -> Result<(), Box<dyn Error>> {
    let schema = schema_for!(Server);
    let builders = Builders::compile(&schema).map_err(|faults| faults.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n"))?;
    for (path, source) in builders.render(Language::Python, "hosting", "1.0.0") {
        println!("{}\n{source}", path.display());
    }
    Ok(())
}
```

Python then calls `server("web", ports=[80])`, and TypeScript `server('web', { ports: [80] })`.

## [01]-[GENERATED_FILES]

`render` takes the name and version of your package and returns the text of each file by its path. It writes nothing.

| [INDEX] | [CONTENT]                       | [TYPESCRIPT]            | [PYTHON]                                         |
| :-----: | :------------------------------ | :---------------------- | :----------------------------------------------- |
|  [01]   | Builders and types              | `definition.ts`         | `python/<package>/__init__.py` and `_records.py` |
|  [02]   | Those of a module such as `aws` | `providers/<module>.ts` | `python/<package>/<module>.py`                   |

Generated code does not run without a small runtime, which you copy from the SDKs. Python has to be 3.15 or later.
- TypeScript: [`values.ts`](../../../sdks/typescript/zirbana/values.ts), and `"imports": { "#*": "./*.ts" }` in your `package.json`
- Python: `_values.py` and `_lists.py` of its [package](../../../sdks/python/zirbana/python/zirbana)

When a module leaves the schema, delete its old file yourself. Generated files start with `Language::header`.

A handle keeps its record to itself. It shows outputs, children and selections alone, so an option `port` and an output `port` never meet. The evaluator of each SDK writes the record where the handle is declared, and its address or key everywhere else. `JSON.stringify` writes the record too.

## [02]-[ANNOTATIONS]

| [INDEX] | [ANNOTATION] | [STANDS_ON]                 | [EFFECT]                                                                                    |
| :-----: | :----------- | :-------------------------- | :------------------------------------------------------------------------------------------ |
|  [01]   | `Builder`    | Record or variant           | Makes a function that takes the listed fields by position                                   |
|  [02]   | `Kind`       | Definition of a name        | Writes the field `id` as `<word>:<name>` and calls the argument `part`                      |
|  [03]   | `Reference`  | Text or list of text        | Takes handles of the listed kinds, or of the entries under a word of `Rows`                 |
|  [04]   | `Children`   | Map of one definition       | Gives each entry an address below its owner. `implied` names the entry of a map without any |
|  [05]   | `Rows`       | Map of a definition         | Lets a handle in the map be selected by itself, as in `api.resource(db)`                    |
|  [06]   | `Outputs`    | Definition of an expression | Lists what each kind of handle supplies, by the tag or kind of its builder                  |
|  [07]   | `Named`      | Text                        | Lets a tagged variant be referred to by this field                                          |
|  [08]   | `Key`        | Text                        | Takes text or what the builder of the variant with this tag returns                         |
|  [09]   | `Copied`     | Definition                  | Takes what that builder returns and copies its fields                                       |
|  [10]   | `Tree`       | Definition of plain data    | Takes maps, lists, fractions and empty values, and tags them by their kind                  |
|  [11]   | `Public`     | Map of expressions          | Takes values that everyone may see, so a private one is a type error in TypeScript          |
|  [12]   | `Unnamed`    | Map of expressions          | Takes a `secret()` without a name, whose key names it. A map of `Rows` does so too          |
|  [13]   | `Version`    | Text                        | Is written as the version given to `render`, and callers do not pass it                     |

Builders are named after the tag of their variant, or else after their definition. A dot makes a module, so `aws.ec2` is `ec2` in `aws`. Handles take the name of their builder, as `Postgres` for `postgres()`.

### [02.1]-[EXPRESSIONS]

One definition of the schema can carry `Outputs`. Its values are known once a program runs, and it has a type for each encoding.

- Handles get one member per output, such as `db.poolUrl`. An entry of a map with `Rows` stands under its owner and key (`app:api/database:db`), every other handle at its own address
- `setting(value)` gives a value of such a map a handle, which other values can use
- `` join`${db.host}:${db.port}` `` in TypeScript and `t"{db.host}:{db.port}"` in Python write a join
- Cases with `Builder` get a function. One named after an encoding has that encoding, as `secret` does. Leave the annotation off a case the runtime writes, as `join` is
- Data under a `Tree` stays as the developer writes it, so a key `output` is a key. Handles in it have to be values, and a refusal names the path
- TypeScript refuses a value of another type in an override and in `localValue`, and a secret without a name outside the map

## [03]-[SCHEMAS]

`Builders::compile` reads draft 2020-12 with a `title` at its root and definitions under `$defs`. It returns its faults with their places in the schema.

- Limits such as `pattern`, `minimum` and `uniqueItems` do not reach the types. Whoever reads the record has to enforce them
- `null` is refused outside a `Tree`, and `schemars` writes it for every `Option`. Mark an `Option<String>` with `#[schemars(default, with = "String")]`
- `allOf`, maps of any value, and fields beside variants or a map are refused. `#[serde(flatten)]` can make those

Names with a digit first get an underscore before them, as in `_2fa`. A variant `delete` has the builder `delete_` in TypeScript, where the word is reserved. Fields that become one parameter are refused, such as `max-size` beside `max_size`. Spell definitions as identifiers. Nothing refuses another name there, and the generated file does not parse.

## [04]-[OPERATIONS]

`operations::Operations` takes the Rust types of an operation result and progress event. Register each operation with its name and Rust input and output types. The generator reads inputs using their deserialization schema and results using their serialization schema.

To share a report across result types, mark its Rust record with `#[schemars(extend("x-result" = stringify!(Report)))]` using the record's name. Register it with `template` and put `ResultParameter` in place of its type argument. Each SDK then exposes one generic record. For nested reports, register each generic record, as [the SDK generator](../../../xtask/sdks.rs) does for `QueueReport` and `DatabaseReport`.

```rust
use zirbana_bindings::operations::{Operations, ResultParameter, Sources};
use zirbana_deployment::requests::{Failure, OperationResult, PROGRESS_PREFIX, Progress, releases::Apply};
use zirbana_deployment::requests::releases::ApplyReport;

let mut operations = Operations::new::<OperationResult<ResultParameter>, Progress>(PROGRESS_PREFIX);
operations.template::<Failure<ResultParameter>>();
operations.register::<Apply, ApplyReport<'static>>("apply");
let Sources { typescript, python, csharp } = operations.render()?;
```

Each source string defines the models and operations for an SDK's engine client. `cargo xtask generate` registers every operation and writes the files.
