# [CLI]

`zirbana` plans, deploys and operates a backend from the definition in the current folder.

```sh
zirbana up
zirbana plan production
zirbana apply production
zirbana logs api.web production --tail 20
zirbana rollback production --out rollback.json
zirbana rollback --apply --plan rollback.json
zirbana backup list production --instance postgres --database app
zirbana cost production --billed-from 2026-11-01 --billed-until 2026-12-01
```

- Reports print as text, or as JSON with `--json`
- `-C <folder>` selects another project and `--timeout <duration>` bounds a project operation
- Failures print causes and recovery commands on standard error and return the exit status below
- `zirbana mcp` serves the same operations to an agent over standard input and output
- `zirbana internal` holds the commands a service or library starts

| [INDEX] | [STATUS] | [FAILURE]                                                                       |
| :-----: | :------: | :------------------------------------------------------------------------------ |
|  [01]   |    64    | Invalid command line                                                            |
|  [02]   |    65    | Refused definition, argument or recorded state, which the caller corrects       |
|  [03]   |    69    | Unavailable provider, machine or service, or a result with unresolved parts     |
|  [04]   |    70    | Defect of the engine                                                            |
|  [05]   |    75    | Cancellation, timeout or a claim another run holds, which a later run can clear |
|  [06]   |    77    | Missing permission or login                                                     |

CLI and MCP operations share requests and failure classes from `zirbana-deployment::requests`.
