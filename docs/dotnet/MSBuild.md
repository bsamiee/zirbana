# [MSBUILD]

MSBuild evaluates the app project to find a place for the generated reader. It also builds the [.NET libraries](../architecture/CSharp.md) and selects the engine executable for a consuming app. These decisions use different inputs.

## [01]-[PROJECTS]

[`Directory.Build.props`](../../sdks/dotnet/Directory.Build.props) supplies the root namespace, implicit imports, nullable annotations, Native AOT compatibility and shared package metadata. Each project states its own target framework, description, references and files to pack.

- [`Zirbana.csproj`][app] adds `Reading.cs` from outside the project folder to `Compile`
- [`Zirbana.Engine.csproj`][engine] references the app library with `ProjectReference`. The package depends on that library
- Both projects use the SDK's default `Compile` items for C# files inside their folders, including generated declarations
- `IsAotCompatible` declares library compatibility. The executable project chooses [Native AOT][aot] with `PublishAot`

[app]: ../../sdks/dotnet/Zirbana/Zirbana.csproj
[engine]: ../../sdks/dotnet/Zirbana.Engine/Zirbana.Engine.csproj
[aot]: https://learn.microsoft.com/en-us/dotnet/core/deploying/native-aot/

### [01.1]-[EVALUATION]

MSBuild processes [properties and imports](https://learn.microsoft.com/en-us/visualstudio/msbuild/build-process-overview) in file order. An import uses the property values at its location. Item definitions follow, then items outside targets. Those items use the final property values and can refer to earlier items. Tasks inside a target see the values available when they run.

- Put shared defaults in the nearest [`Directory.Build.props`](https://learn.microsoft.com/en-us/visualstudio/msbuild/customize-by-directory)
- Import an outer props file explicitly when a nested file needs its defaults. Discovery stops at the first match
- Put a property that depends on a project setting after that setting. A project can override a default from props
- Global properties normally take precedence over project assignments. Each set of global properties can produce a distinct project instance
- Resolve relative imports from the importing file and item paths from the project directory
- Use `$(MSBuildThisFileDirectory)` to refer to a file beside an import, including in a package consumed outside this checkout

### [01.2]-[ITEMS]

[Items](https://learn.microsoft.com/en-us/visualstudio/msbuild/msbuild-items) keep both their identity and metadata. For a source file, `%(FullPath)` identifies the absolute path, `%(Filename)` omits the extension and `%(RecursiveDir)` identifies the portion of a directory matched by `**`.

| [INDEX] | [ATTRIBUTE] | [EFFECT]                             | [USE]                                      |
| :-----: | :---------- | :----------------------------------- | :----------------------------------------- |
|  [01]   | `Include`   | Adds matching items                  | Link source outside the project            |
|  [02]   | `Exclude`   | Narrows the accompanying `Include`   | Omit part of a glob                        |
|  [03]   | `Remove`    | Drops matching items already present | Remove a file from the default compile set |
|  [04]   | `Update`    | Changes metadata on existing items   | Set package paths on files the SDK found   |

For example, `<None Update="$(PackageReadmeFile)" Pack="true" PackagePath="" />` puts the existing README at the package root. An unmatched `Update` adds nothing. An explicit `Include` for a C# file that the SDK already includes can cause a duplicate compile item.

## [02]-[APP_READERS]

[C# discovery](../../crates/definition/configuration/discovery/dotnet.rs) reads the declared `.csproj`. MSBuild's [property and item queries](https://learn.microsoft.com/en-us/visualstudio/msbuild/evaluate-items-and-properties) run without a build target. A file added by a task just before compilation can still be invisible to discovery.

1. When `TargetFramework` is empty, evaluate each distinct entry in `TargetFrameworks` separately
2. For an existing reader, find its path among `Compile` items. Discovery can also match the same file through a resolved path
3. Before the first write, match an explicit item or a `Compile` pattern from `MSBuildItemGlob` after its exclusions and removals
4. Require the reader to compile for every target framework. One exclusion stops generation for that project

To share library types, each framework needs a direct reference to `Zirbana` or `Zirbana.Engine`. Discovery matches the package ID in `PackageReference` or the project file stem in `ProjectReference`. A transitive dependency alone does not declare either item in the app. If any framework lacks the reference, the generator embeds the reader types for the whole project.

Embedded records belong to the app namespace. A worker or fixture expecting a shared library type cannot accept an embedded record with the same fields. Add the dependency to the project that compiles the reader and regenerate it. See [generated source](../architecture/CSharp.md#02-generated_source) for how the app reader uses the library.

### [02.1]-[PROJECT_GRAPH]

[`init`](../design/development.md#031-initialization) finds app candidates from unconditional properties and SDK names. [Build discovery](../design/builds.md#01-sources) follows the app project and its dependencies. Neither decides whether a particular C# reader belongs to `Compile`.

[Project graph evaluation](../../crates/containers/build/ecosystems/project-graph.ps1) sets `Configuration=Release` when following `ProjectReference` dependencies. Reader discovery uses the project's default configuration. A reference conditional on `Release` can therefore appear in the build graph while the generated reader still embeds its types.

[Build recipes](../../crates/containers/build/ecosystems/dotnet.rs) use project paths, imports, linked inputs and `PublishAot` to choose files and images. Keep local packages, imported files and referenced projects inside the captured tree.

## [03]-[PACKAGES]

NuGet [pack metadata](https://learn.microsoft.com/en-us/nuget/reference/msbuild-targets) selects the files in a package. The engine project uses the `EngineRuntimes` property to find staged executables. Its recursive glob preserves the runtime identifier and `native` directory under `runtimes`. When the property is empty, the project omits that glob.

| [INDEX] | [PACKAGE_PATH]                           | [CONSUMER]                                                     |
| :-----: | :--------------------------------------- | :------------------------------------------------------------- |
|  [01]   | `lib/<tfm>/<assembly>.dll`               | Managed project for a compatible framework                     |
|  [02]   | `runtimes/<rid>/native/zirbana`          | Application for the selected operating system and architecture |
|  [03]   | `buildTransitive/Zirbana.Engine.targets` | MSBuild in direct and transitive package consumers             |

NuGet uses the [native asset layout](https://learn.microsoft.com/en-us/nuget/create-packages/native-files-in-net-packages) to select the executable that the app starts as a child process. Keep each executable under its own runtime identifier. The SDK can flatten paths beneath `native/` when copying files.

Referencing the project in a checkout supplies the assembly without installing the package's runtime assets or [transitive build imports](https://learn.microsoft.com/en-us/nuget/concepts/msbuild-props-and-targets). Set [`Engine.Executable`](../../sdks/dotnet/Zirbana.Engine/README.md#041-checkout) to the local executable.

## [04]-[TARGETS]

[`SelectBuildEngine`](../../sdks/dotnet/Zirbana.Engine/Zirbana.Engine.targets) runs after `ResolvePackageAssets` produces `RuntimeTargetsCopyLocalItems`. The filter needs item metadata that exists only at execution time.

- For a build with no `RuntimeIdentifier`, the target keeps engine assets matching `NETCoreSdkPortableRuntimeIdentifier`
- Filtering by `NuGetPackageId` leaves assets from other packages alone
- For an explicit runtime identifier or a publish, the target leaves platform selection to the SDK
- Deploy the publish output for the destination. An ordinary build can contain just the engine for the build machine

[`Engine.cs`](../../sdks/dotnet/Zirbana.Engine/Engine.cs) looks for the executable in the runtime's native search directories and then `AppContext.BaseDirectory`. Keep the runtime-specific asset and the managed files together when moving the output.

### [04.1]-[ORDER_AND_BATCHING]

Give work that consumes a target's output its own name and attach it with `AfterTargets`. Use `DependsOnTargets` when the caller needs the prerequisite to run. A later target with the same name replaces the previous definition.

- Keep files as items through selection. Converting them to a property loses per-file metadata
- Use a transform such as `@(Compile->'%(FullPath)')` to read each item's metadata without splitting the task into batches
- Metadata in a task parameter can [batch the task](https://learn.microsoft.com/en-us/visualstudio/msbuild/msbuild-batching) by distinct values
- Metadata on a target attribute can batch the entire target. Give each batch its own output path
- For [incremental work](https://learn.microsoft.com/en-us/visualstudio/msbuild/incremental-builds), derive each `Outputs` path from its `Inputs` item

Timestamp comparison considers the current inputs. Removing an input can leave an old output on disk. Package the selected items so a file that no longer belongs to the project stays out of the package.
