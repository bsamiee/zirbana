BASE: `6b9786e` · TARGET: `8ac6833` · MODE: `landed adversary`

# Verdict — `fix`

The generated, dependency-free TypeScript accessor stands as the right consumer interface. Its resource vocabulary is incomplete, its configuration resolver diverges from TypeScript's actual behavior, and its tests establish less than the governing decisions require. No redesign of the accessor mechanism is warranted.

The implementation files are unchanged between `8ac6833` and BASE. Decision [471], the architecture's crate directions, and the dependency ledger were subsequently updated in `15e8447`.

## 1. Findings, ranked by harm

### F1 · `fault` · `missing-join` — Stream retention disappears

`crates/catalog/src/lib.rs:117–123` · `crates/document/src/app.rs:109` · Decisions [333], [470], [541]

The catalog assigns streams the queue's three properties, while the stream contract requires `RETENTION` as a fourth property that the sending process reads.

The worked company in `SHAPE.md:177` declares `stream({ retention: '3d' })`. The landed golden instead declares `events: "stream"` and emits no retention in its interface or fixture.

**Change:**

- Add `Property::Retention` and give streams their own property list.
- Change `Request::Stream` to hold its declared retention, implementing [541]'s document form.
- Carry the resolved value through the environment and generated record as `readonly retention: string`.
- Replace the golden's stream request with `{ stream: { retention: "3d" } }` and check that exact value at the worker boundary.

A constant in the worker cannot repair this. Two streams may have different retentions, and neither an application nor an engine running elsewhere should restate them.

### F2 · `fault` · `wrong-fact` — A valid configuration graph can be refused, and an invalid one accepted

`crates/codegen/src/typescript/resources.rs:234–263`

There are three distinct defects in `rooted`:

- A configuration's own root, or a root from a later extension, skips validation of the remaining extensions.
- `seen` is never popped, so a diamond-shaped inheritance graph whose shared ancestor states no root is reported as circular.
- `Option<String>` conflates an omitted `rootDir` with an explicit `null` that cancels inheritance.

I ran TypeScript 7.1.0-beta against an existing base configuration specifying `rootDir: "src"`. Omitting the override inherited that root. Writing `rootDir: null` removed it. Both resolved successfully.

The compiler also refused a missing extension despite the child specifying its own root:

```text
error TS5083: Cannot read file '/dev/absent.json'.
exit=2
```

**Change:** traverse every extension in declaration order, maintaining an active recursion stack rather than an accumulated visited list. Merge root values with three states: unspecified, explicitly cleared, and specified. Apply the child's value last.

TypeScript explicitly documents relative resolution and inheritance precedence in its [extends reference](https://www.typescriptlang.org/tsconfig/extends.html).

### F3 · `fault` · `wrong-fact` — The configuration parser accepts a broader language than TypeScript

`crates/codegen/src/typescript/resources.rs:206–219,235`

`jsonc-parser` 0.34.0's `ParseOptions::default()` enables missing commas, loose property names, single-quoted strings, and other JSON5 constructs. Its `serde` adapter also forwards struct decoding through `deserialize_any`.

TypeScript rejected a missing comma with TS1005 and an array in place of `compilerOptions` with TS5024.

**Change:** configure `ParseOptions` for JSONC rather than JSON5, keeping comments and trailing commas enabled. Use the existing `zirbana_types::Object` adapter for both configuration records so arrays cannot stand in place of objects.

The package remains the appropriate parser. The defect lies in its configuration.

### F4 · `fault` · `self-contradiction` — Reading at call time is incomplete

`crates/codegen/src/typescript/resources.rs:119,140–145` · Decision [297]

The generated module captures the environment object at import time. Mutating its entries works, but replacing `process.env` leaves the accessor reading the former object.

**Trial:** After importing the committed process golden, I replaced the environment with values specifying a different host, port, and setting. `resources()` returned the former values.

**Change:** move the `globalThis` environment lookup inside `resources()`. Keep the empty accessor independent of the environment.

Add a test that imports once, replaces the environment, and reads again. This requires no new type or dependency.

### F5 · `fault` · `self-contradiction` — An accepted declaration can collide with the serialization mechanism

`crates/types/src/identity.rs:74–83` · `crates/codegen/src/typescript/resources.rs:122–129` · Decision [500]

The key grammar accepts `toJSON`, which is also the protocol member installed on the generated record's prototype. The public record's namespace and its serialization mechanism therefore cannot always satisfy their contracts simultaneously.

**Change:** settle this conflict at document validation, with a named refusal for the reserved accessor protocol member, or amend the record representation across its consumers.

Simply renaming the internal helper does not solve this. `toJSON` is the JavaScript protocol's prescribed property name.

The ordinary record's behavior was verified; this collision is a source finding, not a reproduced runtime incident.

### F6 · `fault` · `missing-join` — The worker contract has no compiler proof

`tests/fixtures/portfolio/server.ts:4–11` · Decision [376]

The golden checks that `jobs.store` has type `"postgres"`. It never passes the record into the worker binding, as [376] explicitly requires.

At BASE, the JavaScript packages contain no worker binding. The required test therefore cannot yet be green.

**Change:** add the real worker-binding compile test when that binding enters:

```typescript
const uploads = queue<Upload>(resources().uploads);
const events = stream<Event>(resources().events);
```

Retain the declaration-level type checks. Do not substitute a locally invented worker signature for the absent binding.

### F7 · `structure` · `tame-landing` — The common writer input permits contradictory records

`crates/codegen/src/lib.rs:21–54` · `crates/codegen/src/typescript/resources.rs:189–193` · Decision [471]

The input independently supplies category, member, properties, and an untyped request value. The writer then chooses the last record of each category as that category's common interface. Nothing at this boundary establishes that all records of that category supply the same properties.

`App` also omits the base specified by [471].

**Change:** construct the writer record through one checked projection from the resolved document. Derive properties from the catalog, associate them with the variable names computed by `document`, and make inconsistent combinations unrepresentable. Retain the base at dispatch rather than adding an unused field to every language writer.

Decision [547] concerns declaring-package builders, not accessors; it does not justify duplicating that mechanism here.

No S11 document projection exists yet. Consequently, this is an integration prerequisite, not a demonstrated failure of an existing CLI command.

### F8 · `depth` · `naive-scope` — All configurations do not necessarily compile the app

`crates/codegen/src/typescript/resources.rs:265–285` · Gap [04.10][08]

An application compilation and an unrelated tooling compilation can legitimately have disjoint roots. Requiring the generated file to lie inside both refuses a layout that would compile correctly.

TypeScript distinguishes source inclusion from `rootDir`, as its [rootDir reference](https://www.typescriptlang.org/tsconfig/rootDir.html) explains.

**Change:** determine which compilation projects actually contain the declared app sources. Require compatible roots among those projects alone. Keep the refusal where two relevant projects genuinely cannot share one file.

This needs a compiler-backed fixture containing both an application project and an unrelated tooling project.

## 2. Independent trials

| Trial                                                                                                                              | Result                                    |
| :--------------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------- |
| TypeScript 7.1.0-beta, committed accessor and consumer goldens, strict flags, `isolatedDeclarations`, `noUnusedLocals`, `--noEmit` | Exit 0                                    |
| Node 26.13.1, portfolio golden                                                                                                     | Nine assertions passed                    |
| Node, port 65535                                                                                                                   | Returned a number                         |
| Node, port 65536                                                                                                                   | Refused                                   |
| Node, missing variables and malformed port                                                                                         | One error naming all three                |
| Node, environment object replaced                                                                                                  | Returned obsolete values                  |
| Bun 1.4.5, process golden                                                                                                          | Valid port accepted; invalid port refused |
| Deno 2.9.8, process golden                                                                                                         | Same                                      |
| TypeScript, missing extension                                                                                                      | TS5083                                    |
| TypeScript, missing comma                                                                                                          | TS1005                                    |
| TypeScript, explicit null root override                                                                                            | Removed inherited root                    |

The strongest alternative path resolver, `tsc --showConfig`, was also tried. It resolved root inheritance correctly but returned exit 0 for a configuration extending a nonexistent file. **It is not sufficient on its own.** A compiler-backed approach must obtain configuration diagnostics as well as resolved options.

## 3. Coverage against the ten companies

| Company            | Finding                                                                                            |
| :----------------- | :------------------------------------------------------------------------------------------------- |
| Marketplace        | Payment recording and payout enqueueing require the queue transaction join.                        |
| Tenant SaaS        | Regional placement can change without renaming an accessor; per-region routing remains unresolved. |
| AI product         | Cross-app work delivery cannot depend on one shared application database.                          |
| Ledger             | The separate queue database prevents transactionally coupled posting and notification.             |
| Device fleet       | Missing stream retention directly affects telemetry delivery.                                      |
| Media pipeline     | Bucket addressing options stand; atomic work handoff remains outstanding.                          |
| Analytics          | Stream retention must reach the ingest process without handwritten configuration.                  |
| Mobile backend     | Queue and bucket records cover the first store requirements.                                       |
| Shop               | Order updates and scheduled work need the transaction join.                                        |
| Developer platform | Metering needs complete stream records; additional integration categories remain outstanding.      |

The queue shortcomings are inherited from decisions [282] and [287], not introduced by S10. `research/queue-model.md` establishes the failure domain and transaction boundary; its proposed resolution must precede a claim of complete backend coverage.

## 4. What stands

- One generated file per app, independent of the definition's language.
- Category interfaces with readonly, client-shaped fields.
- App-owned client construction and lifetime.
- Literal S3 addressing and checksum options.
- Aggregate variable refusals.
- Fixtures preserving declared request values, once the stream declaration is corrected.
- Catalog-derived property vocabulary rather than a second enumeration of connection fields.

## 5. Gate, breaks and decisions

The author's later `gate.out` records **2,846 passed, one skipped**, with the metrics test excluded. Gate [08] shows exit 0. The relevant source and golden blobs in that archived checkout match BASE. This is inspected historical evidence, not a fresh Rust gate run.

The supplied `breaks.tsv` records the author's red results. Runtime tests that mutate goldens are distinct from mutations of the writer; byte-for-byte comparison joins the two checks. I did not rerun the Rust mutations because this environment permits no filesystem writes.

No source files changed.

**Decision amendment [471]:** replace “holding its base” with “selected by the app's resolved base, holding each key with its category, resolved member, properties and request.”

**Open row [119]:** reopen the TypeScript configuration portion until F2, F3 and F8 are settled.

**Rows [168], [180], [183]:** unchanged.

**Unverified:**

- Fresh Rust checks: `ZIRBANA_SCRATCH=SCRATCH .claude/tools/check.sh second-landed-8ac6833 -p zirbana-codegen -p zirbana-catalog -p zirbana-tests`.
- Private-copy mutation runs, including configuration diamonds and null overrides.
- Actual worker-binding and fixture-client compatibility.
- Fresh client and container trials from the accessor research.
- Full resolution of package-based `extends` with compiler diagnostics.

The report is delivered here in full. The read-only environment prevented writing its requested scratch copy.

