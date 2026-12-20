# Process and session ownership

## Local operations

A local plan reads the hosts and services it can reach. When the engine has no port assignment yet it can describe the service, but creation still needs a reservation. Local apply installs durable infrastructure. It records the service's credentials, volume and published ports. Repeating it should preserve an existing cluster and change only what differs.

`up` adds application processes for the development session. It reuses services that have already been installed durably and holds its own temporary services separately. `exec` runs one command with the app's connections and returns the command's exit status. Ending a session must leave a durably installed database available. A durable apply cannot take over a conflicting live session's slots.

The session process owns its listener and associated runtime resources. A holder keeps its session alive through the connection. A fixture handle identifies a particular allocation inside it. The last release, including a lost connection, starts the applicable cleanup. An unexpired hold remains authoritative while other holders disconnect. A reused label must refer to the same project and session owner.

Fixtures use real service implementations. A PostgreSQL fixture prepares a template and gives a caller an isolated database, roles and connection values. A template copy must have the requested extensions and effective database defaults. It cannot assume that a setting attached to the source database was copied with its tables. The fixture API must eventually cover every executable form with a distinct lifetime and independent writes.

The fixture client opens one attachment per project directory. An acquisition has a request, an isolation choice and an optional lifetime. Reply IDs correlate concurrent requests. A handle belongs to one attachment, so two projects can use the same numeric handle. The relay releases allocations whose replies could not be delivered and records failures that still need cleanup. PostgreSQL provisioning can finish after the caller disconnects. The relay drains the result and releases the database.

The TypeScript test client accepts either a PostgreSQL request or the descriptor generated for the app. A descriptor pairs the root-relative request with a reader for that app's connection fields. Disposing a fixture concurrently sends one release. A refused release leaves the handle available for another attempt. Generated readers keep their JSON and inspection behavior when the client adds disposal.

## Supervisors

| Owner | Responsibility |
| --- | --- |
| Application | Runs a service process or completes a one-shot task. A process can host a worker. |
| Docker | Runs a container with its declared resources, volumes, networks, restart policy and stop behavior. |
| launchd or systemd | Runs a program in the appropriate user or system domain. Installation, enablement, scheduling and current process state can change independently. |
| Worker | Accepts a delivery, renews its lease, runs a handler and records the outcome. |

Compare the installed unit and the active service. A changed definition may need a reload, a restart or a new timer. A timer firing successfully says nothing about the result of its command. Report a supervisor's inability to honor a requested limit or restart rule where that rule was requested.

A started process can still be unready. A readiness condition belongs to the particular running object. Probe that object before releasing dependents. One-shot completion requires the actual exit result and must survive removal of the completed container. A stop first permits the configured grace period. Cancellation must release streams, listeners, tunnels and any outstanding wait on the child.

## Lifetimes

A durable resource survives a disconnected controller. A session resource follows its holders. A timed resource follows an observed deadline and its renewal policy. Housekeeping owns expired resources, abandoned development state and superseded artifacts that no live owner references. An unreadable deadline is insufficient evidence for deletion. Shared storage and resources belonging to other projects stay outside the sweep.

## Remaining work

A named sandbox should run the same catalog release and expose the same typed values for a bounded lifetime without requiring a project deployment. Complete supervisor parity for logs, inspection, job history, schedules and lifecycle changes. A release task needs a durable release identity. A seed needs the database identity it initialized. A later retry must distinguish the two.
