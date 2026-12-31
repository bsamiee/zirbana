# [TYPESCRIPT]

Where a package, entry, module, name or export of our TypeScript goes, and which source writes the generated part. Use [file organization](../quality/FileOrganization.md) for the order inside a file, [API design](../quality/API.md) for what callers need, and [TypeScript](../typescript/TypeScript.md) for the compiler and the runtime.

## [01]-[PACKAGES]

Our [SDK](../../sdks/typescript/) is one package that people install for definitions, jobs, tests and automation. Beside it stands one package per platform, which has the engine for that system and nothing else.

- Add a capability to the SDK as an entry. A new package needs callers who install it without the rest
- Require no package of others. What an app may bring (a tracing API, a SQL client) is an optional peer or no dependency at all
- Load an optional package with `await import()` at its first use, and share the promise. An absent one is a normal state, a broken one is reported
- Accept a client by the methods the SDK calls, so that no version of its types enters our signatures
- Declare a dependency in the package that imports it, with its version in the workspace catalog
- Select the platform package by `os` and `cpu` in its manifest and `optionalDependencies` in the SDK. No script runs at installation

Development runs the sources. `prepack` compiles them to JavaScript and declarations, and `publishConfig` exchanges the maps of the manifest while the package is packed. Change `exports` and `imports` in both places together.

## [02]-[ENTRIES]

Entries are the keys of `exports`. Everything else in the package is private, whatever it exports.

| [INDEX] | [QUESTION]                           | [ANSWER]                                                   |
| :-----: | :----------------------------------- | :--------------------------------------------------------- |
|  [01]   | Who imports `.`                      | Authors of a definition, who find every builder there      |
|  [02]   | When does a capability get an entry  | When some programs need it and others should not load it   |
|  [03]   | Where do builders of one supplier go | Entry with the supplier's name, through the pattern `./*`  |
|  [04]   | What does an entry export            | Operations, and each type their signatures name            |
|  [05]   | How is an entry named                | For its capability, as its module file is                  |
|  [06]   | Which name may entries share         | Name of one declaration that callers of each have to write |

- Exact keys win over a pattern. Keep names of suppliers apart from names of capabilities
- Loading an entry declares values and starts nothing. An entry that works on import is one a program starts, and `sideEffects` lists it
- Keep the graph of an entry small. A definition loads no worker, and an app that sends a message loads no compiler
- Let tests replace a part through a parameter of the operation. Entries for our tests alone show the inside to everybody

## [03]-[MODULES]

Modules own a capability or a protocol. Files of the package import each other through `#name`, and other packages through their entries.

- Keep an operation with its types, its errors and the private steps it alone uses
- Give a protocol one module for its framing and codec, and let each capability that speaks it keep its own messages
- Put a step that more than one capability uses in the module that owns its inputs. Modules named for sharing (`utils`, `common`) own nothing
- Point value imports in one direction. `import type` may point back, as it is gone at run time
- Keep state in a closure or an instance. A module-level registry needs a reason that spans the process, such as its signal handlers
- Export from the closing section. A name that no other module reads stays out of it
- Read the name and version of the package from its manifest

[Naming](../quality/Naming.md#03-languages) has the spelling of files, constants and types. Public names say what callers do, without the product's name: the specifier has it already.

## [04]-[GENERATED_SOURCES]

Rust owns the document, the operations, the connections and the worker protocol. `cargo xtask generate` writes what TypeScript needs to know about them. Change the source in the right column, never its output.

| [INDEX] | [CHANGE]                                                 | [SOURCE]                                                                  |
| :-----: | :------------------------------------------------------- | :------------------------------------------------------------------------ |
|  [01]   | Field, default, reference or description in a definition | [Declarations](../../crates/definition/project/)                          |
|  [02]   | How builders of all kinds look or convert                | [Bindings](../../crates/definition/bindings/)                             |
|  [03]   | Input, result or progress of an operation                | Its request type in the [engine](../../crates/infrastructure/deployment/) |
|  [04]   | Fields of a connection, and which of them are private    | [Declarations](../../crates/definition/project/), resource connections    |
|  [05]   | How values are read, decoded and printed                 | Template in [configuration](../../crates/definition/configuration/)       |
|  [06]   | Type of a message or of an operation                     | `typescript.rs` of the [bindings](../../crates/definition/bindings/)      |
|  [07]   | Function of a query, call of a client                    | Renderers in [configuration](../../crates/definition/configuration/)      |
|  [08]   | Messages between SDK and worker                          | [Jobs](../../crates/messaging/jobs/)                                      |

Modules of builders open with a line that names their generator, which deletes a module with that line once it no longer writes it. Each reader in an app names its app in the first line.

- Generate what differs by declaration: names, types, tables. Write by hand what is the same for all, and let the generated part call it with data
- Give builders typed signatures over one body. The body gets a description of the call, so a new builder adds no code
- Lower a schema once into named declarations and references. Renderers for each language print those and decide nothing about them
- Print a union as its cases and a generic as a generic. Name a case (`ApplyReportReceipt`) where a reader needs it alone
- Quote a key only if it is no identifier. Wide integers are `number | bigint`, and constants beyond 2^53 end in `n`
- Write equal output for equal input, in the order of the source. Files whose text is unchanged stay untouched

## [05]-[CODE_IN_APPS]

Readers become source files of somebody's app. Its compiler, linter, bundler and runtime see them, under settings we do not know.

### [05.1]-[NAMES]

- Build names from the app's keys with a fixed prefix or suffix (`get…`, `…Message`), and keep both out of the template's own names
- Append an underscore to a reserved word, and a number to the second type of one name
- Use keys of the app or its messages as data in a `Map`, or with `["__proto__"]` in a literal. `{ "__proto__": … }` sets a prototype
- Add members to a record under a symbol, which no key of an app can be
- Escape descriptions for a comment (`*/`), text as JSON, and SQL in a template literal: backslash, backtick, `${` and carriage return

### [05.2]-[SECRETS]

Secrets in a connection must stay out of every printer the platform has. Hold each behind a getter that is not enumerable and returns the value from its closure. `console.log`, `console.dir`, `console.table`, `JSON.stringify`, failed assertions, errors that hold the connection, spread and `structuredClone` then have nothing to show. `inspect` prints it alone when called with both `showHidden` and `getters`.

- Visible fields with a masking `toJSON` and `inspect.custom` still show in `console.dir`, `console.table`, failed assertions and copies
- What printers miss, comparisons miss too. `deepStrictEqual` finds connections equal that differ in a secret alone
- Name the variable in an error, and print the text only of a field that is public
- Extend such a record through `Object.getOwnPropertyDescriptors`, which keeps its getters. Spread drops them, and `#` fields would survive neither
- Leave private fields out of what a browser can load. Neither type nor template mentions them there

### [05.3]-[TYPES_AND_PLAIN_JAVASCRIPT]

Apps get TypeScript source, JavaScript apps included, as Node removes the types itself. JavaScript for both would lose every TypeScript project that emits: the compiler resolves `./resources.js` to `resources.d.ts` and copies no JavaScript, so the output starts without its reader. What is equal for all apps stands in TypeScript files of ours, such as `queries.ts` and `clients.ts`.

Browsers remove no types, so sites without TypeScript get their reader in plain JavaScript. The TypeScript one stands beside it, and the compiler finds the types of `./resources.js` there. Both share the code that reads values. It is a statement of plain JavaScript without an annotation inside, with its types in a file of their own. TypeScript output copies both and adds the type behind the statement:

```ts
type Values = Readonly<Record<string, string | undefined>>;

interface Decoding {
    readonly read: (app: string, values: Values, name: string) => string;
}

const decoding = {
    read: (app, values, name) => {
        const text = values[name];
        if (text === undefined) throw new Error(`app ${app} lacks ${name}`);
        return text;
    },
} as Decoding;
```

`Decoding` types the parameters from outside, and JavaScript gets the statement as it is, so nobody has to find annotations in a body and cut them out.

Connections state each field once, as a constant with its variable and its form. Interfaces derive from that constant (`extends Reading<typeof databaseFields>`), which keeps the documentation of each field in the editor.

### [05.4]-[COMPILER_AND_LINTER]

| [INDEX] | [APP_SETTING]                                | [RULE_FOR_THE_READER]                                                   |
| :-----: | :------------------------------------------- | :---------------------------------------------------------------------- |
|  [01]   | Any strict option, alone or with others      | Compile under all of them, and require none                             |
|  [02]   | `noUnusedLocals`                             | Write a declaration only when something in the file reads or exports it |
|  [03]   | `isolatedDeclarations`                       | Annotate every export                                                   |
|  [04]   | `verbatimModuleSyntax`, `erasableSyntaxOnly` | `import type` for types, no syntax that needs a transform               |
|  [05]   | `types: []`, no `@types/node`                | Declare the globals it reads in its own scope (`declare const process`) |
|  [06]   | Older `lib` or `target`                      | Members that [all its hosts](../typescript/TypeScript.md#01-hosts) have |
|  [07]   | `checkJs`, no TypeScript project             | `// @ts-nocheck` in every file, which keeps its types for the importer  |
|  [08]   | Linter over the whole app                    | `/* eslint-disable */`, which Oxlint honors too                         |

Generated files that import each other meet a choice no app setting solves for all. `./messages.ts` runs in Node, and most compilers that emit refuse it. `./messages.js` compiles and does not exist where Node runs the source. Types can cross with `import type … from './messages.js'`, which is gone at run time. Put types alone into a second file, and what a reader needs at run time, such as the schema of a message, into the reader itself. Code that applies the schema belongs in the SDK.

- Need no package for plain values and connections. Apps that have the SDK can share its types, and queries name the types of the driver
- Read variables when a function is called and open nothing. Importing a reader has no effect
- Type the result of a query after the driver, and set the parsers on the query, as a client with its own parsers gives other values
- Report everything that is missing or malformed in one error, with the command that supplies it

[Discovery](../typescript/TypeScript.md#09-compiler_api) finds the folder that the app's compiler includes. The [definition design](../design/definition.md#06-app_access) says which file goes where and who may change it.

## [06]-[SMELLS]

| [INDEX] | [SMELL]                                               | [REBUILD]                                                    |
| :-----: | :---------------------------------------------------- | :----------------------------------------------------------- |
|  [01]   | Template cut at a text such as `": Decode = "`        | Whole files, with the type behind the statement              |
|  [02]   | `any` in a template, and lint rules turned off for it | `unknown` in the body, types at its binding and exports      |
|  [03]   | Type exported so that `noUnusedLocals` stays quiet    | Type written only for a reader that needs it                 |
|  [04]   | Connection types of an app invented to generate them  | Types printed from the declaration of the connection         |
|  [05]   | Export for one test                                   | Test through the operation, or a parameter                   |
|  [06]   | `../` into another package                            | Entry of that package                                        |
|  [07]   | Same decoder in the SDK and in a template             | Template alone, which the generator also renders for the SDK |
|  [08]   | Entry that a caller imports for its effect            | Function that callers run                                    |
