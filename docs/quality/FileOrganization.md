# [FILE_ORGANIZATION]

Organize packages by the capabilities callers use, files by subject and declarations by their role in that subject.

## [01]-[BOUNDARIES]

| [INDEX] | [BOUNDARY] | [DECISION]                                    |
| :-----: | :--------- | :-------------------------------------------- |
|  [01]   | Category   | Field of work                                 |
|  [02]   | Package    | What a consumer installs and depends on       |
|  [03]   | Target     | What a build compiles or distributes together |
|  [04]   | Folder     | Which subjects readers look for together      |
|  [05]   | File       | Which declarations readers need together      |
|  [06]   | Section    | Which role a group of declarations serves     |
|  [07]   | Subsection | Which members of that group belong together   |

## [02]-[FOLDERS]

Keep a sparse package flat. Put the manifest, roots and the package's primary concept at its root. Open a folder when related modules share a narrower subject.

- Category folders hold packages alone. Manifests and source sit in packages
- Divide each level by one distinction. Use a plural for kinds of one concept and a noun for parts of a subsystem
- Name folders by subject. Vendors, formats and stages sit inside the domain they serve
- Nest a subdomain with siblings of its own. Lift a lone remaining module into its parent
- Declare a concept shared by implementations one level above them
- Keep assets beside their reader
- Match test paths to the code they exercise. Keep shared fixtures with the suites that use them
- No `src`, `utils`, `helpers`, `common`, `types` or `internal` folder or file

## [03]-[MODULES]

Keep a concept whole. A record, its cases, constructors, operations and private dependencies belong together.

- Put a private step beside its caller. An algorithm, codec or resource lifetime with an independent contract takes its own module
- Combine modules that differ in a parameter, an input count or a single case
- Name each operation for its result and keep it with the subject it acts on
- Expose size, format and policy as parameters. Keep variants of one operation behind one signature

## [04]-[DECLARATION_ORDER]

Language rules, dependencies and observable order take precedence over layout. Keep shebangs, file metadata, imports and file attributes first. Files holding a preamble alone need no divider.

[SECTIONS]: Use each applicable role once per file in this order.

| [INDEX] | [LABEL]          | [CONTENTS]                                                       |
| :-----: | :--------------- | :--------------------------------------------------------------- |
|  [01]   | `[MODULES]`      | Module tree                                                      |
|  [02]   | `[VALUES]`       | Independent data, shared settings and lookup tables              |
|  [03]   | `[TYPES]`        | Type declarations, traits, schemas and their implementations     |
|  [04]   | `[OPERATIONS]`   | Functions and implementations for types declared elsewhere       |
|  [05]   | `[FIXTURES]`     | Case inputs, builders, setup, teardown and test doubles          |
|  [06]   | `[TESTS]`        | Suites and cases grouped by behavior                             |
|  [07]   | `[COMPOSITION]`  | Dependency assembly, registrations and application configuration |
|  [08]   | `[ENTRY_POINTS]` | Program execution and functions a host discovers                 |
|  [09]   | `[EXPORTS]`      | Separate lists of public names                                   |

- Open `[TYPES]` with aliases and traits, then concrete types with their implementations. Errors are types
- Keep a dependent value with the operations defining it and a private helper with its caller
- Within a type, order cases, stored state, construction, derived properties, operations and cleanup
- Order operations by lifecycle. Lead with the public operation and follow with its private steps
- Alphabetize interchangeable names. Preserve precedence, stages and iteration order

## [05]-[SUBSECTIONS]

Subsections separate groups a reader looks for separately, named by subject (`[ENCODING]`, `[DECODING]`). A label restating the next name adds nothing.

- Choose one level of subdivision per section and cover all siblings
- Leave opening declarations unlabeled and place shared prerequisites before the first group
- Use the same label for the same purpose across files

## [06]-[DIVIDERS]

Open every populated section with a divider filled to column 90. Subsections stop at the closing bracket. Leave one blank line above and below each.

```text
// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENCODING]
```

Generated files, patches, snapshots and literal inputs keep their producer's format.

## [07]-[CONFIGURATION]

- Group related tables under their shared purpose. Put identity and defaults first, then inputs and dependencies, then work and outputs
- Keep repeated records in one field order. Preserve match priority and overrides
- Alphabetize independent groups by label and rows by package identifier
- Group editor settings by tool or key prefix and order each group by key
- Keep YAML anchors, block scalars and dependent steps in order. Group workflow jobs by dependency
