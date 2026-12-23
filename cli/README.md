# The zirbana command

`zirbana` plans, deploys and operates a backend from the definition in the current folder.

```sh
zirbana up
zirbana plan production
zirbana apply production
zirbana logs api.web production --tail 20
```

- Reports print as text, or as JSON with `--json`
- `-C <folder>` selects another project and `--timeout <duration>` bounds a project operation
- A failure prints its message and causes on standard error, with the next command to run when one recovers from it, and exits with the status below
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

Every request and its failure class is in `zirbana-deployment::requests`, which `zirbana mcp` reads as well.
