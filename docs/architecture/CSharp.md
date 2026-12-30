# [CSHARP]

Where an assembly, a namespace, a file, a type or a member of our C# belongs, and how generated C# comes about. [File organization](../quality/FileOrganization.md), [API](../quality/API.md) and [naming](../quality/Naming.md) hold the rules every language shares. [Functional C#](../functional/CSharp.md) shapes the code itself, and [MSBuild](../dotnet/MSBuild.md) covers project files and packing.

## [01]-[ASSEMBLIES]

Assemblies differ by what their users must have. Put code into the one whose users already have what it needs.

| [INDEX] | [CODE]                                                     | [PLACE]              | [USERS_NEED]                            |
| :-----: | :--------------------------------------------------------- | :------------------- | :-------------------------------------- |
|  [01]   | Connection types, work an app does in its own transactions | `Zirbana`            | Oldest .NET that Microsoft supports     |
|  [02]   | Exchanges with the engine: operations, workers, fixtures   | `Zirbana.Engine`     | Newest .NET, executable of the engine   |
|  [03]   | Builders of a definition and what evaluates them           | `Zirbana.Definition` | Oldest .NET SDK that runs a single file |
|  [04]   | Code that follows from the definition of one app           | File in that app     | Nothing, or `Zirbana` for shared types  |

- `Zirbana.Engine` references `Zirbana`, never the other way. Code that both need goes into `Zirbana`
- `Zirbana.Definition` references neither, as no app loads it
- `Zirbana` depends on Npgsql, whose connections follow a stream and read from a standby, and on the validator of payloads
- `Zirbana.Engine` and `Zirbana.Definition` depend on no package of somebody else
- When no public member shows a type of a package, add `compile` to the default `PrivateAssets` (`compile;contentfiles;analyzers;build`)
- Without `compile` there, namespaces of the package hide names an app imports, as `Resources` of `Corvus.Text.Json` hides the reader of the app
- Accept what an app brings through types of the framework (`DbConnection`, `JsonSerializerOptions`), as a send does
- `Zirbana.Engine` accepts any later `Zirbana`, so an app can pair different releases. Internal members it calls there are part of that contract

## [02]-[NAMESPACES]

Namespaces follow what a caller does in one file, not folders.

- Put everything an app calls or matches by hand into `Zirbana`, also from `Zirbana.Engine`. One `using` then finds all of it
- Give a generated catalog its own namespace (`Zirbana.Operations`, `Zirbana.Definition`). Its names repeat some of the framework (`Process`)
- Write the framework's type in full where a file imports such a catalog (`System.Diagnostics.Process`)
- Put extension blocks into the namespace a caller imports anyway. The static class around them is named for the subject (`Jobs`)
- Keep generated code of an app in `Zirbana.<App>App`. The last word keeps an app called `Operations` away from our own namespaces
- Give each API the app calls a namespace below it, such as `Zirbana.ShopApp.OrdersApi`, so that a second description renames no type of the first

## [03]-[FILES]

- Split a partial type by exchange alone, and name each file for its exchange. It holds the request, the reply, the failures and the private steps
- Keep what all parts share, such as starting and ending the process, in the file named for the type
- Put messages, converters and the JSON context of a protocol beside the code that speaks it

## [04]-[VISIBILITY]

Give a member the narrowest reach that covers its readers.

| [INDEX] | [READERS]                    | [MECHANISM]                                              |
| :-----: | :--------------------------- | :------------------------------------------------------- |
|  [01]   | One file                     | `file` type                                              |
|  [02]   | Our other assembly           | `internal`, granted by `InternalsVisibleTo`              |
|  [03]   | Code we generate into an app | `public`                                                 |
|  [04]   | Apps                         | `public` and `sealed`, or a base only we can derive from |
|  [05]   | Tests of an app              | `virtual` operations of a generated client               |

- Generated code compiles in the app's assembly, so what it calls in our library is public to the app as well. Keep those members few and safe to call
- Converters and classifiers named by an attribute of a public type are public too. A JSON context of an app cannot use an `internal` one (SYSLIB1220)
- Nest public types only as cases of their closed base
- Take an interface where generated or app types have to share members, and a delegate for a single decision
- Limit an operation to some receivers with a constraint on the extension block, not with a check at run time

## [05]-[GENERATED_CODE]

### [05.1]-[SOURCES]

`cargo xtask generate` writes files into our packages, and [`zirbana generate`](../design/definition.md#06-app_access) writes one into an app. Every language gets its files from the same contracts.

| [INDEX] | [CONTRACT]                                   | [DECLARED_IN]            | [RENDERED_BY]                  |
| :-----: | :------------------------------------------- | :----------------------- | :----------------------------- |
|  [01]   | Connections and their fields                 | [Definition][project]    | [Configuration][configuration] |
|  [02]   | Document that a definition produces          | [Definition][project]    | [Bindings][bindings]           |
|  [03]   | Requests, reports and progress of the engine | [Deployment][deployment] | [Bindings][bindings]           |
|  [04]   | Messages between a worker and the engine     | [Jobs][jobs]             | [Bindings][bindings]           |
|  [05]   | What one app declares, such as its resources | Definition of the app    | [Configuration][configuration] |

[project]: ../../crates/definition/project/
[configuration]: ../../crates/definition/configuration/
[bindings]: ../../crates/definition/bindings/
[deployment]: ../../crates/infrastructure/deployment/
[jobs]: ../../crates/messaging/jobs/

Messages of the worker are `internal` and nested in `Protocol`, beside an identifier by which the engine refuses a package of another version. What an app states or reads itself, such as `RetryPolicy`, is public in `Zirbana`. Hand-written C# decides what each message leads to.

### [05.2]-[TEMPLATES]

Split generated code by what varies. The part that is equal for all outputs is a C# file our own library compiles, and the renderer writes declarations around it.

- Keep behavior in the template: parsing, faults, masking. Emit records, fields, attributes and calls into it
- Write a template that compiles as it stands, so that a mistake in it fails our build and not an app's
- Place `using` directives behind the file-scoped `namespace` line. The renderer then replaces the first line and copies the rest
- Copy whole templates. Rules that recognize lines by their text break on the first line nobody expected
- Emit behavior once per output at most. Where each type needs some, derive it from a generic base in the template
- Order the output by the contract and leave dates and versions out, so that an unchanged contract rewrites nothing

Apps that reference `Zirbana` share its types, and others get a copy. Code that has to fit the generator, such as the runtime of the clients, is copied into every app. Shared types let a library accept the connection of any app. Give both forms the same names and members, so that adding the reference changes no line of the app. Embed a type that differs from the shared one, such as a connection without its secrets for a static site.

### [05.3]-[NAMES]

Names in an app's file come from the definition, and the file compiles among names we never see.

- Names are looked up in the namespace itself, then in the directives inside it, then in `Zirbana` and last in the global namespace
- Directives behind the `namespace` line therefore win over the app's types and global directives. Import the namespace of each framework type
- Turn keys into Pascal case, put `_` before a leading digit and number what then repeats
- Reserve the name of the enclosing type, the members of `object` and those a record generates (`Clone`, `Deconstruct`, `PrintMembers`)
- Keep that list in one place for all renderers, and refuse a key early when no spelling can save it
- Keep the names of a description. Write a framework type in full where a schema can have its name (`System.Threading.Tasks.Task`)
- Types of another arity share no name, so a schema `Task` leaves `Task<T>` alone
- JSON contexts have a member per type. State `TypeInfoPropertyName` for a type called like another member (`Options`, `String`)
- Write `@` before a parameter or local named by the app. Keywords are lower case, and `field` is one inside an accessor
- Escape text from the app as a C# literal. In a doc comment, escape `&` and `<` and join the lines

### [05.4]-[BUILD_OF_THE_APP]

Projects of apps compile the file under settings we do not choose.

| [INDEX] | [SETTING]                           | [WHAT_THE_FILE_DOES]                                                      |
| :-----: | :---------------------------------- | :------------------------------------------------------------------------ |
|  [01]   | `LangVersion` of an older framework | Takes nothing newer than the oldest framework we support                  |
|  [02]   | `ImplicitUsings` disabled           | Imports every namespace itself                                            |
|  [03]   | `Nullable`, whatever its value      | States `#nullable enable`, as it is off in generated files                |
|  [04]   | Code style and quality rules        | Opens with `// <auto-generated/>` and ends in `.g.cs`, which skips them   |
|  [05]   | Warnings as errors                  | Compiles without one, compiler warnings reach generated files             |
|  [06]   | `GenerateDocumentationFile`         | Disables CS1573 and CS1591, the only `#pragma` it needs                   |
|  [07]   | Trimming or Native AOT              | Reflects over nothing, as these analyzers read generated files            |
|  [08]   | More than one `TargetFramework`     | Uses members that all of them have                                        |
|  [09]   | Package references                  | Uses types of a driver or of `Zirbana` when every framework references it |

### [05.5]-[SECRETS]

Connection records end up in logs, reports and failure messages. A secret has a type of its own, and each printer of the platform has to miss it.

| [INDEX] | [PRINTER]                                                | [HIDDEN_BY]                               |
| :-----: | :------------------------------------------------------- | :---------------------------------------- |
|  [01]   | `ToString` of the value, interpolation, a record's text  | `ToString` that returns a placeholder     |
|  [02]   | JSON, loggers that read properties                       | No public property or field               |
|  [03]   | Failure while reading it                                 | Name of the variable, never its value     |
|  [04]   | `Console.WriteLine(secret)`, `Append`, `"url=" + secret` | Conversion to `string` that is `explicit` |

- Return the secret type from everything computed out of a secret, such as a connection string
- Leave private fields out of what an app without a server receives. Hiding a value in a public file is no protection
- Offer one way to the text, a cast (`(string)url`) where a driver takes it. With an `implicit` conversion, C# picks a printer's `string` overload
