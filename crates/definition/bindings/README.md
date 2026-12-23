# zirbana-bindings

Typed builder functions in TypeScript and Python from a JSON Schema. Schemas carry one extra keyword, `x-builder`, naming the function that makes a shape, its module and the fields it takes by position.

```rust
use zirbana::Document;
use zirbana_bindings::{Bindings, Language};

fn main() -> Result<(), Box<dyn core::error::Error>> {
    let schema = Document::schema();
    let bindings = Bindings::compile(&schema).map_err(|errors| errors.first().to_string())?;
    for file in bindings.render(Language::TypeScript, "1.0.0").map_err(|errors| errors.first().to_string())? {
        println!("{}", file.path.display());
    }
    Ok(())
}
```

- `Bindings::compile` reads the schema and returns every unsupported shape, builder and name together
- `Bindings::render` returns files with paths relative to the language's package. `render_all` renders several languages and returns the errors of each
- Generated functions import `values.ts` or `values.py` from their package, which marks a value with the line that made it and resolves references
