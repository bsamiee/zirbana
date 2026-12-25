# [ZIRBANA_BINDINGS]

Typed builder functions in TypeScript and Python from a JSON Schema. Schemas carry one extra keyword, `x-builder`, listing the fields its function takes by position. The function takes its name from the variant's tag or the definition, and `aws.ec2` belongs to module `aws`.

```rust
use zirbana::project::Document;
use zirbana_bindings::{Bindings, Language};

fn main() -> Result<(), Box<dyn core::error::Error>> {
    let schema = Document::schema();
    let bindings = Bindings::compile(&schema).map_err(|errors| errors.first().to_string())?;
    bindings.render(Language::TYPESCRIPT, "zirbana", "1.0.0").iter().for_each(|file| println!("{}", file.path.display()));
    Ok(())
}
```

- `Bindings::compile` reads the schema and returns each name it does not define and each builder its shape cannot make
- `Bindings::render` takes the package's name and version and returns files with paths relative to it
- Fields holding what one other function returns are passed beside the arguments, as `environment` takes `machine(...)`
- Generated functions hold their signature and the call that makes the record
- In Python each function returns a class of its own, and unions list the classes they accept
- `build` in `values.ts` or `_values.py` makes the record, marks it with the line that wrote it and resolves references
