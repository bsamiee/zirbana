# [ZIRBANA]

`zirbana` defines apps, their resource requests, environments, machines, networks and routes. Build a definition in Rust or decode JSON produced by another SDK.

```rust
#![feature(default_field_values)]

use zirbana::app::source::{Image, Source};
use zirbana::{App, Document, Environment};

fn main() -> Result<(), Box<dyn core::error::Error>> {
    let image: Image = "docker.io/library/nginx@sha256:5f6331ca5f4e2af66746bb0898921452ecf71e224aba46f2665e8d2467dbcf0c".parse()?;
    let mut document = Document::new("studio".parse()?);
    document.apps.push(App { id: "app:web".parse()?, source: Source::Image(image), .. });
    document.environments.push(Environment { id: "environment:production".parse()?, .. });

    let project = document.compile()?;
    project.document().write_json(std::io::stdout())?;
    Ok(())
}
```

- `Document::decode` reads one document and reports the JSON path of a malformed value
- `Document::compile` checks names, references, cycles and conflicting options together and returns every refusal
- `errors::Refusal` names the declaration it is about, the field inside it, the reason and related declarations
- `diagnostics::SourceMap` turns each refusal into the file and line that wrote it
- `Document::schema` describes the document with the annotations [`zirbana-bindings`](../bindings) builds other languages from

`local.instances` groups resource requests on the development computer. Both local and named environments use `serves` to assign requests to instances.

Each declaration has a `reference::Address`, such as `app:shop/database:db`. `Document::declarations` lists them with their source position, aliases, protection and native ID, and `Document::renames` maps a recorded address to its current one.
