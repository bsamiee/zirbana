# Declaration and application code generation

Compile a Schemars schema with `declaration::Bindings::compile`. Render the compiled bindings for `declaration::Language::TypeScript` and `declaration::Language::Python`. Each artifact carries its package-relative path and source text.

Call `application::render` with an app, its language layout, and the destination. C# takes the evaluated namespace in its layout. Deployment owns file writes and ignore rules.

For TypeScript project discovery, call `application::project::typescript` with the app directory and compiler workspace. With a project config present, the adapter uses the TypeScript package installed for the app, falling back to the compiler workspace. The compiler evaluates inherited configs, references, and file selection before the generated file exists.
