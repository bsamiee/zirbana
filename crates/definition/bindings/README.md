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
    for (path, source) in builders.render(Language::Python, "Builders of our servers.", "hosting", "1.0.0") {
        println!("{}\n{source}", path.display());
    }
    Ok(())
}
```

Python then calls `server("web", ports=[80])`, and TypeScript `server('web', { ports: [80] })`.

[Operations of an engine](#04-operations), a [protocol](#041-protocols) and the [messages](#05-messages) of an app come from the same types and spellers.

## [01]-[GENERATED_FILES]

`render` takes the first line of every file and the name and version of your package. It returns the text of each file by its path and writes nothing.

| [INDEX] | [LANGUAGE] | [BUILDERS_AND_TYPES]                             | [THOSE_OF_A_MODULE_SUCH_AS_AWS] |
| :-----: | :--------- | :----------------------------------------------- | :------------------------------ |
|  [01]   | TypeScript | `definition.ts`                                  | `providers/<module>.ts`         |
|  [02]   | Python     | `python/<package>/__init__.py` and `_records.py` | `python/<package>/<module>.py`  |
|  [03]   | C#         | `Builders.g.cs`                                  | `<Module>.g.cs`                 |
|  [04]   | Rust       | `lib.rs`                                         | `<module>.rs`                   |

Generated code does not run without a small runtime, which you copy from the SDKs. Python has to be 3.15 or later.
- TypeScript: [`values.ts`](../../../sdks/typescript/zirbana/values.ts), and `"imports": { "#*": "./*.ts" }` in your `package.json`
- Python: `_values.py` of its [package](../../../sdks/python/zirbana/python/zirbana)
- C#: `Declaration.cs`, `Evaluation.cs` and `Expression.cs` of its [package](../../../sdks/dotnet/Zirbana.Definition)
- Rust: `declaration.rs` and `evaluation.rs` of its [crate](../declarations)

When a module leaves the schema, delete its old file yourself. The first line tells generated files from your own.

Handles keep their record to themselves. They show outputs, children and selections alone, so an option `port` and an output `port` never meet. The evaluator of each SDK writes the record where the handle is declared, and its address or key everywhere else. `JSON.stringify` writes the record too.

## [02]-[ANNOTATIONS]

| [INDEX] | [ANNOTATION] | [STANDS_ON]                 | [EFFECT]                                                                                    |
| :-----: | :----------- | :-------------------------- | :------------------------------------------------------------------------------------------ |
|  [01]   | `Builder`    | Record or variant           | Makes a function that takes the listed fields by position                                   |
|  [02]   | `Kind`       | Definition of a name        | Writes the field `id` as `<word>:<name>` and calls the argument `part`                      |
|  [03]   | `Reference`  | Text or list of text        | Takes handles of the listed kinds, or of the entries under a word of `Rows`                 |
|  [04]   | `Children`   | Map of one definition       | Gives each entry an address below its owner. `implied` names the entry of a map without any |
|  [05]   | `Rows`       | Map of a definition         | Lets a handle in the map be selected by itself, as in `api.resource(db)`                    |
|  [06]   | `Outputs`    | Definition of an expression | Lists what each kind of handle supplies, by the tag or kind of its builder                  |
|  [07]   | `Key`        | Text                        | Takes text or what the builder of the variant with this tag returns                         |
|  [08]   | `Copied`     | Definition                  | Takes what that builder returns and copies its fields                                       |
|  [09]   | `Tree`       | Definition of plain data    | Takes maps, lists, fractions and empty values, and tags them by their kind                  |
|  [10]   | `Public`     | Map of expressions          | Takes values that everyone may see, so a private one is a type error                        |
|  [11]   | `Unnamed`    | Map of expressions          | Takes a `secret()` without a name, whose key names it. A map of `Rows` does so too          |
|  [12]   | `Version`    | Text                        | Is written as the version given to `render`, and callers do not pass it                     |
|  [13]   | `Recorded`   | Text                        | Makes a function per kind that takes the address of an object declared elsewhere            |

Records flattened into more than one other record can mark their fields with `"x-group": "<name>"`. The Rust file then states them once.

Builders are named after the tag of their variant, or else after their definition. A dot makes a module, so `aws.ec2` is `ec2` in `aws`. Handles take the name of their builder, as `Postgres` for `postgres()`. When every variant of a definition has a builder and none supplies values, they share the definition's name: `ssh()` and `aws.ec2()` both return a `Capacity`. Rust keeps a type per variant beside it, as options are methods there.

Records without a tag are referred to by their `id`. Variants that supply values and can have a name, such as queues, are referred to by that name.

`Recorded` names the module of its functions and what each kind of object supplies, as in `granted.database('shop/production/app:api/database:db').host`. Where a map takes variants, a variant that holds nothing but such an object takes the handles of the kinds under `bound` in its place, and the runtime writes its tag around them. The same holds for a reference to a part that an owner can stand for, as an app does for its only process. In TypeScript the module is a file `<module>.ts`, and `definition.ts` exports it.

### [02.1]-[EXPRESSIONS]

One definition of the schema can carry `Outputs`. Its values are known once a program runs, and it has a type for each encoding.

- Handles get one member per output, such as `db.poolUrl`
- Entries of a map with `Rows` stand under their owner and key (`app:api/database:db`), every other handle at its own address
- `setting(value)` gives a value of such a map a handle, which other values can use
- `` join`${db.host}:${db.port}` `` in TypeScript and `t"{db.host}:{db.port}"` in Python write a join
- `join(...)` in Python writes one too, and a type checker sees its parts
- Cases with `Builder` get a function. One named after an encoding has that encoding, as `secret` does
- Leave the annotation off a case the runtime writes, as `join` is
- Data under a `Tree` stays as the developer writes it, so a key `output` is a key. Handles in it have to be values, and a refusal names the path
- TypeScript refuses a value of another type in an override and in `localValue`
- TypeScript, Python and Rust refuse a secret without a name outside the map. In C# it compiles, and whoever reads the record refuses it

## [03]-[SCHEMAS]

`Builders::compile` reads draft 2020-12 with a `title` at its root and definitions under `$defs`. It returns its faults with their places in the schema.

- Limits such as `pattern`, `minimum` and `uniqueItems` do not reach the types. Whoever reads the record has to enforce them
- No builder writes `null` outside a `Tree`. A field that admits it takes its other values
- Fields beside a map are refused. `#[serde(flatten)]` can make those
- Lists whose items differ in type take a `JsonArray` in C# and `json!` in Rust
- Choices can hold a value or a list of such values
- Any other list or map beside other values is refused, such as text beside a list of numbers. So are lists of lists and maps of maps
- Maps of any value become a type that is open to every field, as for the JSON Schema of a message

Cases of an untagged choice take the name of their Rust variant, for which the generator that writes the schema sets `untagged_enum_variant_titles`. Without a name, their required keys name them. C# and Rust make a function of each such case, as in `Extension.Version("vector", "0.8.7")`. Required fields keep the order of the Rust record, and the others follow by name.

Names with a digit first get an underscore before them, as in `_2fa`. A variant `delete` has the builder `delete_` in TypeScript, where the word is reserved. Fields that become one parameter are refused, such as `max-size` beside `max_size`. So is a field of a builder with a name that a language adds: `declarations`, `options`, `parts`, `sourceFilePath` or `sourceLineNumber`. Spell definitions as identifiers, and unlike the types of the C# runtime, such as `Part`. Nothing refuses another name there, and the generated file does not compile.

## [04]-[OPERATIONS]

`operations::Operations` takes the Rust types of an operation result and progress event. Register each operation with its name and Rust input and output types. The generator reads inputs using their deserialization schema and results using their serialization schema.

To share a report across result types, mark its Rust record with `#[schemars(extend("x-result" = stringify!(Report)))]` using the record's name. Register it with `template` and put `ResultParameter` in place of its type argument. Each SDK then exposes one generic record. For nested reports, register each generic record, as [the SDK generator](../../../xtask/sdks.rs) does for `QueueReport` and `DatabaseReport`.

```rust
use zirbana_bindings::operations::{Operations, ResultParameter, Sources};
use zirbana_deployment::Failure;
use zirbana_deployment::host::progress::Progress;
use zirbana_deployment::requests::releases::Apply;
use zirbana_deployment::requests::{Operation, OperationResult, PROGRESS_PREFIX};

let mut operations = Operations::new::<OperationResult<ResultParameter>, Progress>(PROGRESS_PREFIX);
operations.template::<Failure<ResultParameter>>();
operations.register::<Apply, <Apply as Operation>::Output>(Apply::ID);
let Sources { typescript, python, csharp } = operations.render("Operations of our engine.")?;
```

Types that share a name with another one, or have a word that a language keeps for itself, take the name of a type that holds them in front. So the `Status` of a `Machine` becomes `MachineStatus`. Where that reads badly, state the whole name on the Rust type with `#[schemars(rename = "…")]`. Generic types always need one with their argument, such as `"{T}Survey"`.

Choices between texts alone become one list of words, also when the texts come from different Rust types. Each source string defines the models and operations for an SDK's engine client. C# reads its unions with the [`CaseClassifier`](../../../sdks/dotnet/Zirbana.Engine/Operations.cs) beside them, which takes the first case whose words or required members the value has. `cargo xtask generate` registers every operation and writes the files.

Engines can be newer than the SDK that reads their report. Words that occur in a report therefore admit unknown ones, and completion still offers the known ones. Requests take the known words alone.

| [INDEX] | [LANGUAGE] | [WORD_OF_A_REPORT]                                          | [CASE_OF_A_REPORT]                                          |
| :-----: | :--------- | :---------------------------------------------------------- | :---------------------------------------------------------- |
|  [01]   | TypeScript | `Severity`, which also admits other text                    | Known cases                                                 |
|  [02]   | Python     | `Severity`, which also admits `str`                         | Known cases, in a `TypedDict` open to further keys          |
|  [03]   | C#         | `closed record`, a case per word and `Unrecognized(string)` | `JsonElement` in a `union`, `<Name>Unrecognized` with a tag |

### [04.1]-[PROTOCOLS]

`operations::Protocol` writes the messages between programs that refuse each other unless their versions agree. Its types are closed, and C# keeps them `internal`, apart from those `new` names. `render` takes the first line of the files and the identity both sides compare.

```rust
use zirbana_bindings::operations::Protocol;
use zirbana_jobs::bindings::{Initialize, Request, Response, protocol};

let mut messages = Protocol::new(["RetryPolicy", "Schedule"]);
messages.request::<Initialize>();
messages.request::<Request>();
messages.response::<Response<'static>>();
let sources = messages.render("Messages of a worker.", &protocol())?;
```

Text with `"format": "microseconds"` is a `TimeSpan` in C#, for which the program supplies `MicrosecondsConverter`.

## [05]-[MESSAGES]

`Types::lower` turns JSON Schemas into types: records, words, unions and aliases, with one annotation for each root. A `Contract` holds the schemas of one direction and says which additions of a later version its reader keeps. `Contract::new` refuses them in what a program sends and keeps those with a name in what it receives. Pass the contracts of both directions together, and a definition that is equal in both becomes one type.

Each language has a module that writes these types: `typescript`, `python`, `csharp` and `rust`.

```rust
use std::collections::BTreeSet;
use std::error::Error;

use serde_json::json;
use zirbana::resource::message::{Message, Reference};
use zirbana_bindings::messages::{Contract, Direction};
use zirbana_bindings::pascal;
use zirbana_bindings::types::Types;
use zirbana_bindings::typescript::Spelling;

fn main() -> Result<(), Box<dyn Error>> {
    let message = Message::try_from(json!({
        "$defs": { "Line": { "type": "object", "properties": { "sku": { "type": "string" } }, "required": ["sku"] } },
        "type": "object",
        "properties": { "lines": { "type": "array", "items": { "$ref": "#/$defs/Line" } } }
    }))?;
    let name = |_: Direction, reference: &Reference| if reference.is_whole() { String::new() } else { pascal(&reference.names().join("_")) };
    let (_, types) = Types::lower([Contract::new(Direction::Received, message.schemas())], "Order", &mut BTreeSet::new(), name);
    println!("{}", Spelling { json: "unknown" }.declarations(&types));
    Ok(())
}
```

That prints the interfaces `Order` and `OrderLine`. The closure names definitions, and `Order` stands before every name.

- Types inside a definition take its name and the path to them, such as `OrderLineSize`
- Definitions of one name take that of a definition that holds them in front. In what a program sends, `Input` tells a type from the one it receives
- References without a schema take the name of a type that your program declares
- Schemas with a whole document make types of that document and what it uses. Without one, every definition becomes a type
- Definitions with the keyword `x-result` become one generic type per name
- TypeScript writes a case with a single field where the union stands, as in `{ readonly mail: MailFields }`. The other languages declare it
- Union cases take their name from the constant that tells them apart, or else from their title, their definition or the property they alone have
- `Reading` says how the cases of a union are told apart: by a tag, their only key, the `Mark` of each or by trying them in order
- `Types::holds_json` says whether the Rust types need `serde_json`
