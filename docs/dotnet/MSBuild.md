# [MSBUILD]

MSBuild builds and packs our [.NET libraries](../../sdks/dotnet/), tells the generator whether an app compiles its reader, and selects the engine for an app's output. This guide is for whoever changes those project files, targets and queries. [Architecture](../architecture/CSharp.md) says what belongs in which assembly.

## [01]-[EVALUATION]

MSBuild [evaluates](https://learn.microsoft.com/en-us/visualstudio/msbuild/build-process-overview) a project completely before it runs a target. Each pass sees what the passes before it left.

| [INDEX] | [PASS]                 | [SEES]                                                               |
| :-----: | :--------------------- | :------------------------------------------------------------------- |
|  [01]   | Properties and imports | Properties above, in file order with every import opened in place    |
|  [02]   | Item definitions       | Last value of every property                                         |
|  [03]   | Items                  | Last value of every property, items above                            |
|  [04]   | Targets                | Values at the moment a task runs, items that earlier targets changed |

- Global properties (`-p:Name=value`) win over every assignment in a file. Each distinct set of them is a project instance of its own
- Environment variables become properties too, and any assignment replaces them
- Properties hold text. `@(Compile)` in one stays literal until a target reads it
- Leave out every line that restates a default of the SDK
- `Import` paths start at the importing file and item paths at the project. `$(MSBuildThisFileDirectory)` names a file beside an import
- Properties and targets of the SDK that begin with `_` are private to it. Where we need one, expect a new SDK to rename it

MSBuild imports the nearest [`Directory.Build.props`](https://learn.microsoft.com/en-us/visualstudio/msbuild/customize-by-directory) above a project before the project's own lines, and the nearest `Directory.Build.targets` after them. A nested file has to import the outer one itself.

| [INDEX] | [DECLARATION]                                              | [FILE]                                |
| :-----: | :--------------------------------------------------------- | :------------------------------------ |
|  [01]   | Default both packages share                                | `Directory.Build.props`               |
|  [02]   | Framework, description, references, packed files           | Project file                          |
|  [03]   | Value derived from the framework or another project line   | `Directory.Build.targets`             |
|  [04]   | Work in the build of every consumer                        | `buildTransitive/<PackageId>.targets` |
|  [05]   | Value of one run, such as a version or a folder of engines | Global property on the command line   |

`TargetFramework`, `OutputType` and `Configuration` are still empty in `Directory.Build.props`, unless a global property sets them.

## [02]-[ITEMS]

[Items](https://learn.microsoft.com/en-us/visualstudio/msbuild/msbuild-items) have an identity and metadata. `%(FullPath)` is the absolute path, `%(Filename)` leaves out the extension and `%(RecursiveDir)` is the part of the folder that `**` matched.

| [INDEX] | [ATTRIBUTE] | [EFFECT]                              | [USE]                                  |
| :-----: | :---------- | :------------------------------------ | :------------------------------------- |
|  [01]   | `Include`   | Adds matching items                   | Source from outside the project folder |
|  [02]   | `Exclude`   | Narrows the `Include` beside it       | Part of a pattern                      |
|  [03]   | `Remove`    | Drops items that earlier lines added  | File the SDK compiles by default       |
|  [04]   | `Update`    | Sets metadata on items already listed | Package path of a file the SDK found   |

- Every `.cs` file below the project folder compiles by default, generated ones included. A second `Include` of one fails the build
- `Update` that matches nothing reports nothing
- `Include` with a literal path adds the item even when the file does not exist. Patterns add files that exist at evaluation
- Empty properties at the start of a pattern make it search from the root of the disk. Put a condition on the item
- Keep files as items. Joined into a property they lose their metadata, and a `;` in a name splits them

## [03]-[QUERIES]

### [03.1]-[READERS]

Before it writes a reader, the [generator](../../crates/definition/configuration/) asks MSBuild whether the app's project compiles that path and which of our libraries it references. It uses [`-getProperty` and `-getItem`](https://learn.microsoft.com/en-us/visualstudio/msbuild/evaluate-items-and-properties) without a target, so MSBuild evaluates and builds nothing. `MSBuildProvideItemGlobs=Compile` adds the [patterns](https://github.com/dotnet/msbuild/blob/main/documentation/Built-in-Properties.md) of the project as `MSBuildItemGlob` items, for a file that does not exist yet.

- One property prints as text. More properties or any items print as JSON
- Files that a target generates are missing, and so are imports from packages nobody restored yet
- `MSBuildItemGlob` holds one item per pattern, with its `Include`, its `Exclude` and every later `Remove` as metadata
- Paths without a wildcard are left out there. The `Compile` items hold them, also before the file exists
- Write `%3B` for a `;` inside a value of `-p:`, as MSBuild splits the argument there

Evaluate each framework of a project apart. With `TargetFrameworks`, the outer evaluation has an empty `TargetFramework` and the items of no framework. Pass `-p:TargetFramework=<name>` for each entry, and accept the reader only when all of them compile it.

References count when the project states them for every framework, as a package identifier or as the file name of a project. What packages and projects bring along stands in the assets file of the last restore (`ProjectAssetsFile`), under each framework with the assemblies the compiler gets. Before a restore, the projects it refers to are evaluated as well, and one that cannot be evaluated refuses the reader by its name. When one framework lacks the reference, the reader embeds its types for all.

- Pass secrets of a private feed as environment variables, and keep evaluated values out of diagnostics
- Turn off node reuse for a query, so that no process stays behind

### [03.2]-[PROJECT_GRAPH]

[Image builds](../../crates/containers/build/) load `ProjectGraph` of the app's own SDK to find the projects, imports and linked files an image needs. The graph follows `ProjectReference` items of the evaluation. References that a target adds are missing.

- Image builds evaluate `Release` and reader queries the project's default configuration. A reference under a condition on `Release` is in one alone
- Read values through the project instance (`GetPropertyValue`, `Items`, `ImportPaths`). The text of the file holds conditions and imports unresolved
- `init` reads project files as XML, without an SDK. It can trust unconditional lines alone and leaves the rest to the user
- Members of `Microsoft.Build` and `NuGet` come from the SDK in the image. Use those its oldest supported version has

## [04]-[TARGETS]

`AfterTargets` attaches work behind a target of the SDK, and `DependsOnTargets` states what has to run first. [Targets](https://learn.microsoft.com/en-us/visualstudio/msbuild/target-build-order) run once per project instance.

- Give each target a name of its own. A later target of the same name replaces the first, also when a package brings one of them
- MSBuild checks a target's `Condition` first, then runs its dependencies. Values they compute come too late for it
- `AfterTargets` runs when the other target was skipped by its condition, too
- Items a target changes reach other targets once it has finished
- Conditions on item metadata (`'%(NuGetPackageId)' == '…'`) work inside targets, where MSBuild batches the element by that metadata

Our engine package adds a target to the build of every app that uses it. It runs after `ResolvePackageAssets`, which lists the native files of all platforms, and keeps the engine of the build machine.

- Filter by the identifier of our package, and leave the files of all others alone
- Leave the list whole for a publish or a stated `RuntimeIdentifier`, where the SDK selects the platform
- Editors run it on every design-time build. Write no file there and start no process

## [05]-[PACKAGES]

[`dotnet pack`](https://learn.microsoft.com/en-us/nuget/reference/msbuild-targets) takes the assembly and every item with `Pack="true"`. A folder in `PackagePath` keeps the `%(RecursiveDir)` of a pattern below it. The SDK [flattens](https://learn.microsoft.com/en-us/nuget/create-packages/native-files-in-net-packages) folders below `native/` when it copies them.

| [INDEX] | [PACKAGE_PATH]                        | [READ_BY]                                                          |
| :-----: | :------------------------------------ | :----------------------------------------------------------------- |
|  [01]   | `lib/<framework>/`                    | Projects of that framework or a later one                          |
|  [02]   | `runtimes/<platform>/native/`         | Apps on that operating system and architecture                     |
|  [03]   | `buildTransitive/<PackageId>.targets` | Builds of direct and indirect consumers. No other name is imported |

- References to a project bring its assembly alone. Files under `runtimes/` and `buildTransitive/` reach consumers of the package
- Analyzers of a package reach every project behind it, whatever `PrivateAssets` says, as the SDK takes them from the lock file
- Remove such analyzers from `Analyzer` in `buildTransitive/<PackageId>.targets`, and import that file beside a project reference
- References to our packages in `examples/` and `tests/fixtures/` become [references to their projects](../../examples/Directory.Build.targets)
- Definitions in both folders turn `PublishAot` off, as the engine does. NuGet.org lacks the packages Native AOT needs from an SDK preview
- Copies of an example outside the checkout restore our packages from `vendor/zirbana`
- Pass `Version` as a global property. The referenced library then packs with it and becomes a dependency on that version or a later one
- `DeterministicTimestamp`, which our `Directory.Build.props` takes from `SOURCE_DATE_EPOCH`, makes archives reproducible. An empty one turns that off
- Programs in a package can arrive without execute permission. Set `UnixFileMode.UserExecute` before the start
- Find a packed program through `NATIVE_DLL_SEARCH_DIRECTORIES` of `AppContext`, and beside the app after a publish
- Doc comments reach users of a package through `GenerateDocumentationFile`, which also reports public members without one (CS1591)
- Targets of a package cannot add references or change frameworks, as restore runs without them
