# Declaration and application code generation

Compile an annotated Schemars schema with `declaration::Bindings::compile`. Use `Bindings::render` for one language or `Bindings::render_all` for a package release. `RenderOptions::version` supplies the version for generated Python declarations. `Language::header` identifies the generated source files. Declaration artifacts carry package-relative paths.

Use `application::Workspace::new` to discover the compiler layout for an application. `Workspace::locate_all` prepares placements for a project and reports failures by app name. Each placement carries a workspace-relative path. `Placement::render` or `Target::render` renders the app's declared resource access without looking up any runtime values.

Workspace discovery runs Cargo metadata, TypeScript's installed compiler or MSBuild as appropriate. TypeScript placement runs the inspector through Node's native type stripping. `Toolchain` can supply the command search path and an additional TypeScript compiler root. Python discovery reads the active build backend's `pyproject.toml` settings. TypeScript and JavaScript static sites can load values from `/zirbana.json`. An app's process or fixture supplies runtime values to the generated reader. Deployment owns writes, ignore rules and publication.

`DeclarationError` identifies an unsupported schema, builder or generated name. `application::ProjectError` reports project placement failures and preserves diagnostics from native tools.

Both capabilities are enabled by default. Enable the `declaration` or `application` Cargo feature alone when a consumer uses only that interface.
