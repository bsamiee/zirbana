# [RENAME_CLI]

Lines of `ARCHITECTURE.md` that change in the commit that moves the binary's package to `zirbana-cli` in `crates/cli` under `DESIGN.md` decision [492], with line numbers as of `ce16eec`.

- Line 62: "The engine" is the word of every file for that program. Its binary is `zirbana`, built by the package `zirbana-cli` in `crates/cli`, as Typst, Wasmtime, SQLx, and Diesel build theirs, since the package `zirbana` is the Rust development package of `DESIGN.md` decision [393], and `engine` names libraries `[R]`.
- Lines 72, 73, 77, 78: the `[CRATE]` cell `zirbana` reads `cli` (`cli`, with `types` on line 73)
- Line 388: `│   ├── cli             # the binary zirbana-cli: src/commands, then check, mcp, and lifetimes as each gains code`, and a line `│   ├── zirbana         # the Rust development package of fixtures, decision [393]` enters with that package's first code
- Line 421: `| [10] | `cli` | The binary package `zirbana-cli`, `[[bin]] name = "zirbana"`, with one file per command under `src/commands` | `typst-cli`, `wasmtime-cli`, `sqlx-cli`, `diesel_cli` |`
- Line 426: - A crate's folder drops the product's prefix and its package keeps it (`crates/types` is `zirbana-types`), as Restate and Temporal name theirs, and the binary is `zirbana` of the package `zirbana-cli` in `crates/cli`
- Lines 481 to 484: the diagram's node reads `cli["zirbana-cli, the binary"]`, and each edge leaves `cli`
- Line 490: - `zirbana-cli` uses every engine crate, and the diagram draws its direct edges to the top of each chain
