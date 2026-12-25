# [ZIRBANA_BINDINGS]

`zirbana-bindings` turns a JSON Schema into typed builder functions for TypeScript and Python. A program calls them to write a record of that schema, and its type checker refuses a wrong one. One extra keyword, `x-builder`, says which records get a function and what their fields refer to. `Annotation` of [`zirbana`](../project/README.md) writes it from a `schemars` attribute. The crate needs a nightly Rust toolchain.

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
    for file in bindings.render(Language::PYTHON, "hosting", "1.0.0") {
        println!("{}\n{}", file.path.display(), file.source);
    }
    Ok(())
}
```

Python then calls `server("web", ports=[80])`, and TypeScript `server('web', { ports: [80] })`.

## [01]-[GENERATED_FILES]

`render` takes the name and version of your package and returns texts with paths. It writes nothing.

| [INDEX] | [CONTENT]                       | [TYPESCRIPT]            | [PYTHON]                                         |
| :-----: | :------------------------------ | :---------------------- | :----------------------------------------------- |
|  [01]   | Builders and types              | `definition.ts`         | `python/<package>/__init__.py` and `_records.py` |
|  [02]   | Those of a module such as `aws` | `providers/<module>.ts` | `python/<package>/<module>.py`                   |

Generated code calls a small runtime that `render` does not return. Copy it from the SDKs, for TypeScript [`values.ts`](../../../sdks/typescript/zirbana/values.ts), and for Python [`_values.py`](../../../sdks/python/zirbana/python/zirbana/_values.py) and [`_lists.py`](../../../sdks/python/zirbana/python/zirbana/_lists.py). TypeScript imports it as `#values`, so your `package.json` needs `"imports": { "#*": "./*.ts" }`. Python has to be 3.15 or later.

- When a module leaves the schema, `render` no longer returns its file. Delete the old one, which starts with `Language::header`
- Builders are named after the tag of their variant, or else after their definition. A dot makes a module, so `aws.ec2` is `ec2` in `aws`
- Fields that hold what one other builder returns take it beside the arguments, as `environment` takes `machine(...)`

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

## [03]-[SCHEMAS]

`Bindings::compile` reads draft 2020-12 with a `title` at its root and definitions under `$defs`. It stops at the first keyword it cannot read. All other faults come together, each with its place in the schema.

- Types come from `type`, `$ref`, `const` and `enum` of text, `anyOf`, `oneOf`, `items`, `properties`, `patternProperties` and `additionalProperties`
- Limits such as `pattern`, `minimum` and `uniqueItems` do not reach the types. Whoever reads the record has to enforce them
- `null` is refused, and `schemars` writes it for every `Option`. Mark an `Option<String>` with `#[schemars(default, with = "String")]`
- Fields that become one parameter are refused, such as `max-size` beside `max_size`. Builders also use the names `options` and `declarations` themselves
- Refused as well are `allOf`, maps of any value, and fields beside variants or a map, as `#[serde(flatten)]` can make them

Fields keep their names, such as `max-size` or `from`. Python functions take them as `max_size` and `from_`. Names with a digit first get an underscore before them, as in `_2fa`. A variant `delete` has the builder `delete_` in TypeScript, where the word is reserved. Spell definitions as identifiers. Nothing refuses another name there, and the generated file does not parse.
