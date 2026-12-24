# [ZIRBANA_BINDINGS]

Typed builder functions in TypeScript and Python from a JSON Schema. Schemas carry one extra keyword, `x-builder`, naming the function that makes a shape, its module and the fields it takes by position.

```rust
use zirbana::project::Document;
use zirbana_bindings::{Bindings, Language};

fn main() -> Result<(), Box<dyn core::error::Error>> {
    let schema = Document::schema();
    let bindings = Bindings::compile(&schema).map_err(|errors| errors.first().to_string())?;
    bindings.render(Language::TYPESCRIPT, "1.0.0").iter().for_each(|file| println!("{}", file.path.display()));
    Ok(())
}
```

- `Bindings::compile` reads the schema and returns each name it does not define and each builder its shape cannot make
- `Bindings::render` returns files with paths relative to the language's package
- Generated functions hold their signature and a description of the call. `build` in `values.ts` or `_values.py` turns both into the record, marks it with the line that made it and resolves references
