# [ZIRBANA_BINDINGS]

`zirbana-bindings` turns a JSON Schema into typed builder functions for TypeScript and Python. A program calls them to write a record of that schema, and its type checker refuses a wrong one. The keyword `x-builder` in the schema says which records get a function. `Annotation` of [`zirbana`](../project/README.md) writes it from a `schemars` attribute. The crate needs a nightly Rust toolchain.

```rust
use std::error::Error;

use schemars::{JsonSchema, schema_for};
use zirbana::schema::Annotation;
use zirbana_bindings::{Bindings, Language};

#[derive(JsonSchema)]
#[schemars(transform = Annotation::Builder(vec!["name"]))]
struct Server {
    name: String,
    #[schemars(default)]
    ports: Vec<u16>,
}

fn main() -> Result<(), Box<dyn Error>> {
    let schema = schema_for!(Server);
    let bindings = Bindings::compile(&schema).map_err(|faults| faults.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n"))?;
    for (path, source) in bindings.render(Language::PYTHON, "hosting", "1.0.0") {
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

## [02]-[ANNOTATIONS]

| [INDEX] | [ANNOTATION] | [STANDS_ON]           | [EFFECT]                                                                                    |
| :-----: | :----------- | :-------------------- | :------------------------------------------------------------------------------------------ |
|  [01]   | `Builder`    | Record or variant     | Makes a function that takes the listed fields by position                                   |
|  [02]   | `Kind`       | Definition of a name  | Writes the field `id` as `<word>:<name>` and calls the argument `part`                      |
|  [03]   | `Reference`  | Text or list of text  | Takes declarations of the listed kinds in place of their addresses                          |
|  [04]   | `Children`   | Map of one definition | Gives each entry an address below its owner. `implied` names the entry of a map without any |
|  [05]   | `Named`      | Text                  | Lets a tagged variant be referred to by this field                                          |
|  [06]   | `Key`        | Text                  | Takes text or what the builder of the variant with this tag returns                         |
|  [07]   | `Copied`     | Definition            | Takes what that builder returns and copies its fields                                       |
|  [08]   | `Version`    | Text                  | Is written as the version given to `render`, and callers do not pass it                     |
|  [09]   | `Inferred`   | Argument or option    | Retains the type of the supplied value in the TypeScript result                             |
|  [10]   | `Program`    | Program value         | Lists the connection fields each resource can supply to TypeScript environment variables    |

Builders are named after the tag of their variant, or else after their definition. A dot makes a module, so `aws.ec2` is `ec2` in `aws`.

TypeScript infers connection fields from the supplying app's resource and source. A static file app exposes public fields alone. Use `connectionField(key, field, { app })` to keep that selection when another app reads the value inside a join.

## [03]-[SCHEMAS]

`Bindings::compile` reads draft 2020-12 with a `title` at its root and definitions under `$defs`. It returns its faults with their places in the schema.

- Limits such as `pattern`, `minimum` and `uniqueItems` do not reach the types. Whoever reads the record has to enforce them
- `null` is refused, and `schemars` writes it for every `Option`. Mark an `Option<String>` with `#[schemars(default, with = "String")]`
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
let Sources { typescript, python, dotnet } = operations.render();
```

Each source string defines the models and operations for an SDK's engine client. `cargo xtask generate` registers every operation and writes the files.
