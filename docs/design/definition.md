# From a declaration to an application

A project has one executable entry point. Ordinary language modules can contribute apps, machines and named environments. A program can also declare a single container or daemon with no application. Adding a deployment must leave the local program usable.

## Current contract

The TypeScript and Python packages evaluate the entry point and return a versioned document with source positions. The Rust model supplies the shared schema and the descriptions used to generate builders. A required positional argument belongs to the builder signature. Extra options belong to the same declaration. Omission, an explicit null, an empty collection and a default can mean different things. Each language must preserve the distinctions the shared model admits.

A kind and a local name identify a resource. An app owns its keys. A process belongs to an app. A service request belongs to the app and key that declared it. Placement binds a request to an instance, and a share is the part of that instance the request can use. A service might give it a database, a key prefix or a bucket. A change of machine leaves the app's key unchanged.

The engine resolves references, conflicting names, capability requirements and shared limits before constructing executable work. Independent errors retain their own subjects and source locations. A failure to evaluate one input prevents conclusions that depend on it.

| The app supplies | The engine supplies |
| --- | --- |
| Source from Node, Python, Rust, .NET, a file tree or an existing image | A build or image selection for the intended platform |
| A process with an argument vector, optional port, limits, readiness and stop behavior | The executable, its connections, supervision and placement |
| A named service request | The appropriate interface and concrete values for the selected environment |
| A plain setting or a secret reference | A runtime value in the app's environment |
| A one-shot process | Completion and exit status with a receipt for deployment work |

## Application interfaces

The engine writes an ignored, typed file in the consuming application. The writer uses the app's project conventions to find its compiler root or package. TypeScript configuration can extend another project. Cargo packages can have several targets. Python source roots and .NET project boundaries also affect placement. A wrong choice can silently exclude the generated file or put the same declaration in two compilations.

TypeScript, Python, Rust and C# can consume these interfaces. A resource type describes what the application receives. Values come from the selected environment when the process starts. A direct database URL, a pooled URL and a read URL carry different session guarantees. A build must never freeze a local connection into an image.

## Work still required

C# and Rust need declaration hosts that produce the same document and source diagnostics. All four runtimes need the same work delivery and transaction behavior. Complete app-to-app references, telemetry addresses and the separation of release tasks from first-database seeds. Resolve these distinctions at the declaration boundary so an undeployable form cannot appear to have completed.

One logical change should have one identity across the human plan, JSON, the CLI, automation and MCP. Preserve unresolved inputs, operations already completed and failures in the same result. A named operation must resolve its target or explain an ambiguity. A default must never select an arbitrary matching replica.
