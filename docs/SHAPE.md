# The consumer contract

A project has one entry point, `backend.ts` or `backend.py`, at its root. It can compose ordinary modules. Run the engine in that directory.

```ts
import { app, backend, node, postgres } from 'zirbana';

export default backend('studio', {
    apps: [app('portfolio', node('./apps/portfolio'), { needs: { db: postgres() } })],
});
```

```python
from zirbana import app, backend, node, postgres

studio = backend("studio", apps=[
    app("portfolio", node("./apps/portfolio"), needs={"db": postgres()}),
])
```

The two examples describe the same project. `studio` identifies the project. `portfolio` owns a request named `db`. A second app may independently call its database `db`. Their names have different scopes.

## What the engine reads

- An app specifies a source, processes, settings and needs. A source can use Node, Python, .NET or Rust, a directory of files or an image. Build inputs and runtime settings have different lifetimes.
- A request names the capability a consumer receives. A reference to a declared queue can give one app the sender and another the receiver. The relationship survives serialization. Matching names alone establish no relationship.
- A process owns its entry, resources, readiness and stop behavior. Running, ready and completed describe different outcomes. A daemon is supervised by the operating system. A worker is application code receiving work.
- An environment selects applications, machines, service instances, placements and routes. It holds the choices that vary by deployment. A machine supplies capacity. An instance supplies a service. A route points at a serving process or resource.
- A vendor form supplies a specific implementation. Selecting object storage for uploads does not implicitly choose the engine state store or the backup destination.
- The app file exposes only the values requested by that app in its language. The engine generates it at use time. It is ignored by Git. Language bindings, generated app files and packaged engine binaries have separate responsibilities.

## Operating a backend

Commands run from the directory containing the definition. An omitted environment selects local operation. A named environment selects the machines and placement declared for that environment.

| Command | Effect |
| --- | --- |
| `zirbana emit` | Write the requested app interfaces and their ignore rules, then print the document. Definition errors carry the closest source location the declaration host can supply. |
| `zirbana plan --json` | Describe the local declaration and planned infrastructure changes. |
| `zirbana plan production --json` | Resolve placement, images and dependencies. Report evidence from providers, SSH hosts, Docker and installed databases. Missing evidence and infeasible capacity remain visible. |
| `zirbana apply` | Reconcile local infrastructure. |
| `zirbana up` | Hold a local session for services and apps. |
| `zirbana exec api -- node task.ts` | Run an app command locally with its declared environment and connections. |
| `zirbana apply production` | Reconcile supported machines, Docker workloads, services, app processes and supervised daemons. The remote workloads survive CLI exit. |
| `zirbana connect machine:web production` | Open SSH on the named machine. A command after `--` runs there. |
| `zirbana connect api.db production` | Open the client for the service requested by `api` as `db`. A process address such as `api.web` selects the running container. |
| `zirbana logs api.web production --follow` | Follow container output. Prefix the name with `web/` to select a particular machine. |
| `zirbana metrics production --json` | Sample the selected machines and services. Use `--otlp` to export to an OpenTelemetry collector. |
| `zirbana unlock <unit>` | Release a specified state claim. The previous holder must have stopped acting on that environment. |

TypeScript and Python run the definition. App interfaces are also available in Rust and C#. A provider quote, an observed instance and a provisioning request have different effects. Selecting a size asks for capacity evidence. A reference to an existing server identifies the host to observe. An explicit creation request allows the engine to allocate one.

## Contract for growth

The app's need and its type stay fixed. Moving it changes the environment's binding. The proposed change must show the source and destination, whether data moves, the dependencies that must be ready, and what can be recovered. Explicit sharing exposes the shared budget and failure domain. A form that cannot satisfy a required option gives the exact reason. A default may choose among feasible alternatives only.
