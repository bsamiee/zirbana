# [JAVASCRIPT]

Write new code of ours in [TypeScript](../typescript/TypeScript.md), whose guide also has the hosts, JSON, streams and processes. Plain JavaScript stays where a program has to run without a build or without our tools.

## [01]-[FILES]

| [INDEX] | [FILE]                                                 | [RUNS_ON]                               | [WRITTEN_BY]                  |
| :-----: | :----------------------------------------------------- | :-------------------------------------- | :---------------------------- |
|  [01]   | Readers and queries of an app without TypeScript       | Node that the app chooses, or a browser | [Templates][templates]        |
|  [02]   | `dist/` of the SDK                                     | Node 26 and later                       | Compiler, from the TypeScript |
|  [03]   | [Stand-in for the engine][engine], apps under `tests/` | Node of the shell or image              | Hand                          |

Generated files get their types from a `.d.ts` beside them. [Code in apps](../architecture/TypeScript.md#05-code_in_apps) says how one template gives both languages, and [hosts](../typescript/TypeScript.md#01-hosts) which members a reader can use.

- Test for a missing function where a reader can do without it. Syntax is read before any test runs, so an older host refuses the whole file
- `.js` is a module under `"type": "module"`, and without a `type` when it has an `import` or `export`. Under `commonjs`, `export` fails to parse

## [02]-[VALUES]

No compiler refuses a wrong call, so a value has to be right where it is built. The forms are those of [functional TypeScript](../functional/TypeScript.md), without their types.

- Build each kind of value in one function. Readers of a misspelled field get `undefined` and no error
- Destructure parameters with their defaults (`{ close = [], status = 0 }`). Defaults replace `undefined` alone, so `null` from JSON stays
- Decode where text arrives. `typeof null` is `'object'`, and `instanceof` fails for a value of another realm, where `Array.isArray` works
- `JSON.parse` makes `__proto__` an ordinary field. `Object.assign` then sets a prototype from it, and a spread copies it as a field
- Keys that look like whole numbers come first in every listing of an object. Use a `Map` where the order of insertion counts
- `Object.freeze` holds for one level and leaves the entries of a `Map` open

[engine]: ../../tests/sdks/engine.js
[templates]: ../../crates/definition/configuration/

[Module detection](https://nodejs.org/api/packages.html#determining-module-system) · [Order of keys](https://tc39.es/ecma262/#sec-ordinaryownpropertykeys)
