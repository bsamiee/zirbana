# How the engine works

One Rust engine interprets the definition. A declaration package runs ordinary language code and emits a document. The engine resolves it, reads actual systems, plans changes and drives the systems that own each effect. Applications consume generated values. They do not load the engine to use their own database.

## Ownership

| Crate | Owns |
| --- | --- |
| `zirbana-cli` | Arguments, declaration host invocation, diagnostics, process lifetime and exit status |
| `zirbana-document` | Decoding, names, typed references, catalog, supported inputs, semantic refusals and schema description |
| `zirbana-codegen` | Language builders and app interfaces derived from the description, including language-specific project layout |
| `zirbana-session` | Local session protocol, socket ownership, connected and timed holds, fixture handles and cleanup after release |
| `zirbana-plan` | Pure resolution of requests, placement, budgets, addressing, connection values and state units |
| `zirbana-deployment` | Selection and ordering of effects, observations, executable actions, deployment records and reports |
| `zirbana-state` | Ownership, credentials, port assignments, environment claims and file or object persistence |
| `zirbana-shares` | Service-specific operations that give a request its database, role, prefix, bucket or router |
| `zirbana-docker` | Local, guest and remote Engine endpoints, object identity, convergence, readiness, expiry and cleanup |
| `zirbana-image` | Source identity, build inputs, registry resolution, image acquisition, BuildKit and transfer |
| `zirbana-machine` | Linux prerequisites and the changes needed to make an SSH account usable |
| `zirbana-files` | Durable directory creation, staged writes and atomic file replacement on the local host |
| `zirbana-ssh` | Connections, commands, files, channel forwarding and cancellation |
| `zirbana-supervisor` | launchd and systemd services, timers, files, observed state and process control |
| `zirbana-terminal` | Terminal modes and cancellable interactive input and output |
| `zirbana-vendors` | Cloud API clients, offer evidence, resource identity, DNS, network peers, hosted catalogs and secret inputs |
| `zirbana-metrics` | Container, PostgreSQL, pooler and Redis observations, availability, history, Prometheus ingestion and OpenTelemetry transport |
| `zirbana-worker` | In-memory and PostgreSQL work stores, deliveries, leases, settlement, retry, scheduling and durable steps |

An SDK owns a domain operation, the types its consumer needs and the reason that operation can fail. Keep wire types at the client boundary. Use the underlying client directly when that is already the right interface. The command layer chooses work. It should not decide how PostgreSQL quotes identifiers, a cloud interprets quota or a supervisor retains a job.

## From request to process

1. The CLI selects one declaration entry. TypeScript and Python hosts emit the same document format. Decode once into identities and requests. Keep an app's request key, a declared reference and the name of a physical resource distinct. Aggregate independent faults with paths to the corresponding inputs. A compiled project owns its document and lookup indexes. The document's source map locates the primary and related sites for both declaration and runtime refusals.
2. Resolve each request to a share on an instance. A share identifies what one consumer owns within a service. An instance chooses the implementation and where it runs. Explicit sharing joins compatible requests. Independent requests retain separate ownership. A sender, receiver, database owner and reader can refer to the same system with different privileges.
3. Collect account, registry, state, machine, Docker and service evidence. Reading a plan must not create infrastructure. Retain unknown values and failures. A current machine observation is stronger evidence than a provider offer. Eligible process placements must fit resources, image architectures and requested copy counts. A failed assignment has no effective placement.
4. Bind the request to the observed service and the process to its execution context. A CLI client on the developer machine needs a forwarded or loopback address. A peer container needs the service endpoint on its network. Generate each app's settings and connection properties from that binding.
5. Apply effects by identity. Dependency edges order acquisition, network and storage preparation, service readiness, share reconciliation and process start. Tasks that run once use completion receipts. Continuous processes must meet their declared readiness. Remove obsolete resources only when their replacements and remaining dependents permit it.

The current local and named plans share domain rules and drivers. A named report describes placement and observed evidence. It does not yet serialize every executable effect. Applying reconstructs work, obtains ownership and reads the target again. A durable plan that can be handed to another controller must also carry the observations and identities that justified it.

## Execution and ownership

**Local.** A durable apply assigns ports and credentials under the user state store, reconciles Docker services, declared containers and OS jobs, and retains them after exit. A development session additionally launches application processes. It reuses durable services and owns temporary objects separately. Session labels and held connections determine cleanup. A fixture uses the service's actual implementation with isolated data. The owner of the last live handle releases it.

**Named.** The controller reads an environment and acquires its claim. It records a pending identity, resolves existing machines or resumes a supported purchase, then connects over SSH. Docker requests use the remote Engine transport. Host-side service administration can use scoped forwarded ports. Remote app containers and supervisor jobs remain under the target's control when SSH closes. The controller stores the applied identity after the required actions complete.

**State.** Local and named state can live on the invoking machine. A configured object store can hold named state. Native file locks and conditional object writes have different failure modes. The record owns stable assignments, generated values, volume placement and native service identity. A lost cluster is different from a service that has yet to start. An allocation request is different from an observed server. Keep those distinctions through retries.

**Recovery.** The current implementation uses several native receipts. A deployment records pending and applied identities. A container replacement identifies its predecessor and candidate. A job can hold a lease and a settlement record. These scopes are independent. Losing an SSH reply does not prove the command failed. Restoring a container cannot reverse a write to a shared volume. A cross-machine move without a transfer operation must stop before another empty volume is created.

## Interfaces and delivery

Declaration packages produce definitions. The app file provides typed access in TypeScript, Python, C# or Rust. A package distributing a CLI binary has a different purpose from a declaration host. The worker library is separately usable by a program that consumes background work. The engine can operate its infrastructure without that program importing an infrastructure SDK.

Cargo builds the CLI and its integration targets together. The workspace also owns the worker suite and the maintenance tool for generating language packages and updating pins. Nix supplies the development environment and assembles the catalog's PostgreSQL images. A published multi-platform digest binds a release to concrete artifacts. Building and distributing Zirbana itself is separate from delivering a customer's app.

The intended deployment record must eventually identify immutable app artifacts, each provider action, the state revision it used, the traffic destination and the last recoverable data position. Native evidence belongs with the corresponding operation. A single success flag for the entire environment cannot represent a partially completed release.
