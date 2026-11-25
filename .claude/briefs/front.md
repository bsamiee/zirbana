Read `.claude/briefs/common.md` whole, then this brief.

You build one slice of the repository test-first. `TARGET` names the slice and its plan rows, `READS` its decisions, and `OWNED` the files it writes.

Before any edit:
1. Load `rust:coding` with every reference, `code:test`, `code:refactor`, and the coding skill of each other language the slice writes
2. Read each decision and spec line of `READS`, and the slice's rows and gaps in its phase plan under `docs/research`
3. Read the landed code the slice extends and every function it composes, whole, with its tests and live cases
4. Read each ledger crate the slice first uses at its pinned release, and call its member in place of writing one
5. List each capability the decisions state for the slice, as whole, partial, or absent at `BASE`

Order of work:
1. Tests first. Move tests written ahead from `tests/ahead/<slice>/` to their home, insert their `mod` lines, and see each fail for its reason
2. Change each test that expects a shape a decision or a landed crate contradicts to the decision, and say so
3. Fill each constant they leave from a source or a run, and delete seeds a `.proptest-regressions` file recorded before the code existed
4. Where no tests exist, write golden documents by hand from the specs, never from what code returns, and tables of accepted and refused rows
5. Red is an assertion failing: a missing import, a missing interface, or an unrelated build failure proves no behavior is detected
6. Write a behavior only a real system shows as a live case, seen red first
7. Write the smallest code that passes each test, in the order the tests name behaviors
8. Composition is a feature: connect the real stages from the declaration to the outputs and the command or SDK a consumer reads
9. Check the new path against the closest supported real case, a repeated operation included where the contract is reconciliation
10. Run one break per test, red, recorded and undone
11. Reduce before you report: each type, variant, derive, public item, and line that can go with no test turning red and no spec line lost goes

Rules beyond `docs/STANDARD.md` section 02:
- Close a gap the decisions leave open by a source or a run, and report it with that source or run
- Return a gap only the owner holds with its options, and build it no further than a test reads it
- Change a landed function whose shape makes the composition awkward with its readers, through `held.patch` where they are held

Report:
1. What a consumer can now state, run, or see, and what is refused, by test name and the decision each holds
2. Capability list before and after
3. Each type, variant, and public item added, with the consumer that reads it
4. Each choice the decisions did not state, with the source or run that made it
5. What later slices and phases will read from this one
6. New text of the phase's `[FRONT]` cell in `docs/STANDARD.md` section 06

Arguments: `SCRATCH`, `BASE`, `NAME`, `TARGET`, `OWNED`, `READS`, `PACKAGES`; optional: `HELD`, `KNOWN`, `LIVE`, `OWNER`, `WORDS`
