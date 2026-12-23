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
- A failure prints its message and causes on standard error, with the next command to run when one recovers from it, and exits with a `sysexits` status
- `zirbana mcp` serves the same operations to an agent over standard input and output
- `zirbana internal` holds the commands a service or library starts

`errors.rs` holds the only table of exit statuses. Every operation is in `zirbana-deployment`.
