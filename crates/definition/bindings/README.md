# [ZIRBANA_BINDINGS]

Typed builder functions in TypeScript and Python from a JSON Schema. One extra keyword, `x-builder`, says which records have a builder and what their fields refer to. `Annotation` of [`zirbana`](../project/) writes it from a `schemars` attribute.

```rust
use core::error::Error;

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
    let bindings = Bindings::compile(&schema).map_err(|errors| errors.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n"))?;
    bindings.render(Language::PYTHON, "hosting", "1.0.0").iter().for_each(|file| println!("{}\n{}", file.path.display(), file.source));
    Ok(())
}
```

Python then calls `server("web", ports=[80])`, and TypeScript `server('web', { ports: [80] })`.

- `Bindings::render` takes the package's name and version and returns files with paths relative to it
- Builders take the name of their variant's tag when it has fields, else of their definition. `aws.ec2` belongs to module `aws`
- Fields holding what one other builder returns are passed beside the arguments, as `environment` takes `machine(...)`
- In Python each function returns a class of its own, and unions list the classes they accept

## [01]-[ANNOTATIONS]

| [INDEX] | [ANNOTATION] | [STANDS_ON]           | [EFFECT]                                                            |
| :-----: | :----------- | :-------------------- | :------------------------------------------------------------------ |
|  [01]   | `Builder`    | Record or variant     | Makes a function that takes the listed fields by position           |
|  [02]   | `Kind`       | Definition of a name  | Writes the field `id` as `<word>:<name>` and calls it `part`        |
|  [03]   | `Reference`  | Text or list of text  | Takes declarations of the listed kinds in place of their addresses  |
|  [04]   | `Children`   | Map of one definition | Gives each entry an address below its owner                         |
|  [05]   | `Named`      | Text                  | Lets a tagged variant be referred to by this field                  |
|  [06]   | `Key`        | Text                  | Takes text or what the builder of the variant with this tag returns |
|  [07]   | `Copied`     | Definition            | Takes what that builder returns and copies its fields               |
|  [08]   | `Version`    | Text                  | Is written as the version given to `render`                         |

## [02]-[SCHEMAS]

`Bindings::compile` reads draft 2020-12 with a `title` at its root. It stops at the first keyword it cannot read, and reports all faults of builders and definitions together, then all of annotations. Each refusal names its place in the schema.

- Types come from `type`, `$ref`, `const`, `enum`, `anyOf`, `oneOf`, `items`, `properties`, `patternProperties` and `additionalProperties`
- Limits such as `pattern`, `minimum` and `uniqueItems` leave a type as it is. Whoever reads the document enforces them
- Refused are `null`, words that are no text, `allOf`, open maps, and fields beside variants or a map, which `#[serde(flatten)]` makes
- Refused as well are an undefined `$ref`, a position that names no field, builders that share a name and an annotation whose target has no builder

Generated functions call `build` of a runtime module, `#/values` in TypeScript and `_values` in Python. This package leaves it out. Take it from the SDKs, [`values.ts`](../../../sdks/typescript/zirbana/values.ts) and [`_values.py`](../../../sdks/python/zirbana/python/zirbana/_values.py).
