# [CLI]

`zirbana` plans, deploys and operates a backend from the definition in the current folder.

```sh
zirbana up
zirbana plan production
zirbana apply production
zirbana logs app:api/process:web production --tail 20
zirbana daemon status daemon:sync
zirbana daemon restart daemon:sync production --machine machine:worker-1
zirbana rollback production --out rollback.json
zirbana apply --plan rollback.json
zirbana backup list production --instance postgres --database app
zirbana cost production --billed-from 2026-11-01 --billed-until 2026-12-01
```

Name a declaration by its address (`app:api/process:web`, `app:api/database:db`, `container:proxy`). For `connect` and `logs`, put `machine:<name>/` before it to select a host. `logs app:api` reads every replica of every process and starts each line with its address.

Use `daemon status` to read process state and `daemon restart` to request a restart from the supervisor. Local requests address the current checkout. Named requests inspect declared machines and machines retained in deployment state. Use `--machine` to select a host. Restart requires one installed unit across user and system scopes.

To deploy a reviewed release from a second checkout, use the same engine release, evaluated definition, schema files and state store. Development builds (`0.0.0`) require identical engine bytes. Share state across machines through a [store](../docs/design/definition.md#05-stores) of its own, and set `ZIRBANA_ROOT_KEY` to an identity from `age-keygen -pq`. Supply credentials on each runner. Claims left by a stopped runner expire a minute after their last renewal. `state unlock` ends them at once.

```sh
zirbana plan production --out release.json
zirbana apply --plan release.json
```

Save a complete plan for named environments with existing SSH hosts with Docker and PostgreSQL on Docker or [DigitalOcean within its deployment limits](../docs/design/postgresql.md#01-server_and_connections). The plan records the digest of each image, or of each captured source not built yet. Non-PostgreSQL services, queues, streams, routes, ingress, any `backup` bucket, networks, machine assets, retirements, moves, standalone containers and daemons require ordinary `apply`. A partial report cannot be saved.

`apply --plan` also runs the plans `rollback --out` and `destroy --out` save. Run the same command to resume a deployment. If an input or a required live resource changed independently, review a new plan. On existing SSH hosts, replaying a completed plan verifies that recorded database, PgBouncer and application containers keep their IDs and remain running, then returns its release.

- Reports print as text, or as JSON with `--json`
- `-C <folder>` selects another project and `--timeout <duration>` bounds a project operation. An open `connect` or `exec` session outlives it
- Failures print causes and recovery commands on standard error and return the exit status below
- `zirbana mcp` serves the same operations to an agent over standard input and output
- `zirbana prune` removes what ended sessions, expired containers, unused engines and old build inputs left in this home, and `--system` on a machine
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
