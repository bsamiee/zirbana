BASE: 6f01ce0. This is the second round, in `draft` mode and adversary stance, of `pick.md`: emitted bodies stay, one function per builder, and no kernel factory enters.

## 1. Verdict: `fix`

The pick holds against the kernel factory, but not for the editor reason it was offered on. With stubs, the editor experience is the same in both forms. What settles it is Python's own argument binding, the type check of each body, and C# and Rust, which need a body per builder.

The pick also misses the fault that harms a writer most. No type checker runs during `npx zirbana plan` or `uv run zirbana plan` (`ARCHITECTURE.md` 04.2), so the runtime refusal is the only one a writer gets. Today the emitted TypeScript drops a wrong reference without refusing it.

## 2. Faults, ranked by harm

**F1 `fault`, `missing-join`.** Bears on `crates/codegen/src/typescript/builders.rs:180-181`, `python/builders.rs:333-337`, and `SHAPE.md` 07.1 ("A refused document names the path of the field at fault").
- Each projection prints `value.id` without checking that the value is a thing. On the BASE package with Node 26.13.1:
  - `environment("production", { on: "web", machines: [web] })` printed `{"machines":[…],"id":"environment:production"}`, with `on` gone.
  - `on: { name: "web" }` printed `{"id":"environment:production"}`.
- Python does refuse, but names no field. It raised `KeyError 'id'` and `TypeError string indices must be integers, not 'str'`, both at `_generated/__init__.py:764`.
- Change: each projection step becomes a kernel call that the emitted body prints, and the call refuses any value no builder of that kind returned:
  ```ts
  export function id(thing: { readonly id: string } | undefined, kind: string, at: string): string | undefined {
      if (thing === undefined) return undefined;
      if (typeof thing === 'object' && thing !== null && called in thing && typeof thing.id === 'string' && thing.id.startsWith(`${kind}:`)) return thing.id;
      throw new TypeError(`${at} takes a ${kind} that \`${kind}(...)\` returned, and was given ${JSON.stringify(thing)}`);
  }
  ```
- Trial result: ``TypeError: environment(): `on` takes a machine that `machine(...)` returned, and was given "web"``. The stack read kernel `id`, then `environment`, then the writer's line, and `tsc` exited 0 on the body. Python takes the same helper over `_Written`.
- Caveat: with `exactOptionalPropertyTypes` on, a helper that returns `undefined` into an optional key still fails with TS2375. The conditional spreads of `review-codegen.md` Plan B are still owed.

**F2 `wrong-fact`.** Bears on the pick's implied reason, `foundation.md` 1.2 "Owner", and the Option B cost in `review-codegen.md` F13.
- Hover and error text get worse only in foundation's `const` and `Protocol.__call__` form.
- TypeScript: `tsc` 7.1.0-beta on BASE already writes `dist/generated/zirbana/cloudflare.d.ts` as `export declare function r2(): "cloudflare.r2";` with its JSDoc. `package.json` `exports` serves exactly those `.d.ts` files, so the published surface is declarations in either form.
- Python: I put a trial `.pyi` beside a data-driven `.py` and drove ty 0.0.109 over LSP. It matched the emitted `def` on every point I checked:
  - Hover read `def r2() -> Literal["cloudflare.r2"]` with its doc.
  - The same three diagnostics came back, with the same codes at the same columns.
  - Go to definition landed in the `.pyi`.

**F3 `wrong-fact`.** Bears on the peers `approach-01-02.md` F2 cites. Both actually emit a typed body per item that calls a kernel, which is the form F1 lands:
- Aspire `AtsTypeScriptCodeGenerator.cs:1166-1193` at `8e5d6a8a0d` emits a body per capability: locals from options, an args object, then `invokeCapability`.
- Pulumi `pkg/codegen/nodejs/gen.go:906` at `25fbecc613` emits `resourceInputs["<prop>"] = <arg>;` per resource.

**F4 `self-contradiction`.** `approach-01-02.md` F2 says the factory "eliminates" the `exactOptionalPropertyTypes` bug.
- With stubs, the checker reads only the stub. TS2375 goes away because nothing checks a body against its declaration any more.
- A wrong row, such as a bad tag or a misplaced key, would then pass every checker.
- Emitted bodies are checked against their own signatures, and that check is how `review-codegen.md` F2 found six faults.

**F5 `coupling`.** Bears on what a fifth language costs (`ARCHITECTURE.md` 04.1).
- A C# static method and a Rust `fn` must have a body. A factory there still emits a forwarding body per builder, plus a row interpreter over boxed values.
- TypeScript and Python would declare and interpret while C# and Rust emit bodies, which is two generator paradigms side by side.
- Under the pick, all four languages print a signature plus a body of kernel calls.

**F6 `omitted-caveat`.** Bears on Python's argument binding.
- The emitted `def` refuses natively, at the writer's frame:
  - `r2() got an unexpected keyword argument 'buckt'`
  - `machine() missing 1 required positional argument: 'capacity'`
  - `r2() takes from 0 to 1 positional arguments but 2 were given`
- The trial factory used `inspect.Signature.bind` with `__signature__` and `__name__` set, and its refusals were worse:
  - The messages drop the builder's name: `got an unexpected keyword argument 'buckt'`, `missing a required argument: 'capacity'`, `too many positional arguments`.
  - Each is raised from `inspect.py:3245`, `:3169`, or `:3175`.
  - `__module__` reads `zf._kernel`, and the runtime signature has no annotations.
- Stubs also open a new fault: the checker and the runtime can disagree within one language.

**F7 `reduction`.** Bears on `typescript/builders.rs:168-201` (`picked`) and `python/builders.rs:315-354`.
- `STANDARD.md` 02[06] is already met, because what differs per builder is description data that one generator function reads.
- The duplication left is the expression trees each generator writes: the `===` and `is` chains, the `Held::Among` rfold, and the tagged `Object.values(...)[0]`.
- Change: `description` decides each field's step once, as `referred`, `uncalled`, `keyed`, and `attached` already do. Each generator then prints `_kernel.<step>(value, <literal data>)`.
- This removes both chains and the silent fallback to the last word (`review-codegen.md` F6), because `_kernel.word` throws on a builder it does not list.

## 3. Trials

All trial files are under `SCRATCH/agents/second-draft-builders/trial/`.

| Trial | Result |
| :--- | :--- |
| Emitted TypeScript, wrong references (`ts/wrong.ts`) | `on` dropped twice, `source` passed as text, and `apps: []` threw at `zirbana.ts:780` in `environment` |
| Emitted Python, wrong calls (`py/wrong.py`) | 3 native binding refusals and 2 projection faults that name no field |
| Factory Python (`py/factory`) | Printed the golden forms, with binding text as in F6 |
| ty over LSP (`tools/lsp.py`) | Stub and emitted gave the same hover, diagnostics, and definition target |
| Kernel-call body (`middle/`) | `tsc` exited 0, with the refusal and stack shown in F1 |

`written.json` positions come out the same in every form. `definition.ts` and `_kernel._own` skip every frame inside the package, wherever the kernel sits. I read this in the code but did not run it.

What stands after this round:
- One emitted function per builder.
- No row interpreter and no stubs.
- Each projection step is a kernel call that refuses with the builder and field named.

The strongest alternative that removes the cause is to move projection into the engine, which would mean writing it once. It fails because `keyed` needs object identity: two `secret()` settings serialize to the same JSON, so the engine cannot tell which key each came from.

## 4. Decision text

This amends `review-codegen.md` Decision C, and goes to `specs.md` for numbering:

> Each builder of a declaring package is one generated function whose signature is the runtime and whose body is a record of kernel calls, one per field step that `description` decides: identity, reference, row, uncalled word, keyed, attach. Each step refuses, at the writer's call, a value no builder of its kind returned, naming builder and field. No kernel interprets rows, and no stub stands apart from its body, since a definition runs with no checker, Python binding errors are its own only from a `def`, a body is checked against its declaration only where it is written, and C# and Rust need a body per builder.

## 5. Closing

- **What changed:** nothing in the repository; there are trial files only. The brief's hook refused the report file, so this message is the report. I deleted the trial's `dist` build folder.
- **Breaks:** none, since this round ran in draft mode.
- **Decisions:** this amends Decision C of `review-codegen.md` as section 4 states. It closes no row of `STANDARD.md` section 08, and the row [156] caveat stands beside F1.
- **Spec line the code contradicts:** `SHAPE.md` 07.1 ("names the path of the field at fault"), against `typescript/builders.rs:180`.
- Unverified: the line counts in `foundation.md` 1.2. Landing F7 in a copy and running `cargo nextest run -p zirbana-codegen` settles them.
- Unverified: that the TypeScript language server shows the same hover over a stub `.d.ts`. It follows from how `.d.ts` files work, and driving `tsserver` through `trial/tools/lsp.py` settles it.
- Unverified: whether Alchemy and Prisma project per field. Reading `packages/hetzner/src/Server.ts:354` and Prisma's `ClassFile.ts:39-40` at their newest releases settles it.
