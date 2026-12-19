# Engineering decisions

## Own the operation

Use the component that understands the format or protocol. Let Cargo resolve a workspace, PostgreSQL resolve extensions, BuildKit evaluate a build, and the provider report which offer a region supports. Keep the distinction between a catalog listing, an allocation, and an observed running resource. A wrapper that changes names while preserving the same input, output and failure adds another API to maintain.

The public API belongs to the crate that can uphold it. Model the choices a caller can actually make. Prefer a library type where it already expresses the contract. Give a new type a job such as preserving units, ownership or identity. An enum earns its variants when cases have different valid inputs or behavior. A diagnostic needs a stable operation, a subject and the original cause. Retain structured upstream errors until the boundary that presents them.

Keep version selection in package manifests, toolchains, lockfiles and image pins. Use the newest usable upstream release, including a prerelease. Read the API of that version before adding glue. A package name reserved for future use or an installer that shells out to a peer does not supply a client. Generated clients should follow the owner's API description. Keep product decisions outside generated bindings.

## Preserve behavior across effects

Resolve identity before issuing an effect. A successful request can still leave the desired state unmet. Read the native result that establishes completion. A live daemon can lack the requested database, a restarted container can keep its ID, and a successful write of a configuration file can leave the old configuration active.

Combine independent results and retain the subject of each failure. A dependency stops only the work that needs it. Keep ordering when resources compete for a port, a volume, a writer or an API revision. Cancellation releases resources owned by the operation. Durable external work needs a way to recognize its outcome on the next run.

## Keep evidence proportionate

Start a repair with the smallest existing case that exposes the error. Derive the expected result from the user's observable contract or the native system. A different error, an unchanged fixture, a field copied from the implementation and a task that simply exited are all weak evidence. Keep a behavior in the least expensive environment that can discriminate it. Reuse the same behavioral case for equivalent implementations. Reserve snapshots for reviewed public output whose shape matters.

Use pure inputs for planning, a real process for process semantics and the actual service for protocol behavior. Mocks model a specific independent failure boundary. They cannot establish provider compatibility or successful deployment. Timeouts bound a wait for a named event. Elapsed time alone says nothing about readiness, expiry or cleanup.

Own scratch space for the whole run. Keep ordinary files in the runner's temporary area. Use a short private directory where Unix sockets require it. Reap the process, close the listener, and release its files, containers, anonymous volumes and networks on every exit. Keep durable state and reusable build inputs distinct from disposable resources. Never reclaim another project's cache to hide a leak.

## Pay for work once

The CLI package owns both integration targets. They use Cargo's binary path for that package. The Python editable install can relink that same executable. Let the install finish before running CLI consumers from the same target directory. The portable target runs independently of host services. The host target uses native execution profiles for service, machine and account prerequisites. The separately consumable worker keeps its own suite. CI builds and ships artifacts and provides real remote hosts when required.

Use one dependency graph where features agree. Keep large generated SDKs out of downstream debug information, retain useful engine backtraces and assign code generation settings in native profiles. Diagnose duplicate compilation from Cargo units, versions, features and targets. Distinguish bytes produced by a clean build from retained artifacts of earlier source or profile combinations.

For a performance claim, name the workload, machine, profile and baseline. Report the measured result and any cost it displaced. Inline size, allocation count, peak live bytes, resident memory, I/O, latency and throughput answer different questions. A smaller future can move an allocation to the heap. A streaming API can retain an entire buffer or a background task. Count retained resources through completion, failure and cancellation. An unchanged result is useful when a proposed optimization would weaken the contract.
