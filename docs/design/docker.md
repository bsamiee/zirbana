# Docker, builds and replacement

## How a deployment reaches the engine

Zirbana uses the Docker Engine API through Bollard. On Linux the client reaches a Unix socket. A configured socket can also select an external daemon. A managed Mac guest supplies a Linux engine, storage and forwarding. A named machine uses the existing SSH connection and Docker's standard input and output transport. Each HTTP connection owns its transport through the response or protocol upgrade. An interactive exec can outlive the initial HTTP exchange.

The installed engine baseline is Docker 29.10.2. The client uses API 1.57. A working endpoint also needs a suitable platform, image store and network path. The local guest, an external daemon and a remote bridge have different host addresses. Never infer the app's reachable address from the controller's loopback interface.

## From source to image

The engine reads one source tree for the build. A project can consume a file tree, an existing image or a native Node, Python, .NET or Rust build. Resolve package manager inputs, project references, inherited configuration and local dependencies in their own ecosystem. Preserve path spelling and distinguish restore inputs from source changes so a code edit can reuse installed dependencies. Build arguments, target platform and generated app access also affect the result.

On the first source build that misses the target's image cache, Zirbana makes Git available on the SSH machine before offering the snapshot to BuildKit. With a running daemon, pulling an existing image or reusing a build requires no package installation. A machine that needs Docker also receives the machine baseline.

BuildKit receives the selected inputs. Consume status and output while the solve is running so a full stream cannot stall the other one. A failed solve must keep the diagnostic from the failing program. A registry index, its platform manifest and its image configuration each have a different digest. Use the digest the receiving image store exposes for the comparison. Select the correct platform before declaring an image available.

## What changes

Observe project identity, container names and IDs, labels, effective runtime settings, attached networks, volumes and image defaults. Labels carry intent and ownership. Use inspection to uncover independent edits after creation.

| Observation | Required action |
| --- | --- |
| Running configuration agrees | Keep the container. An attached readiness condition still applies. |
| A live setting can change in place | Update it and preserve identity. Removing a device limit that can survive omission requires replacement. |
| A stopped service should be running | Start it and wait for its own readiness evidence. |
| Image, startup files, command, mounts or another creation setting differs | Prepare the candidate and preserve the predecessor until the handover permits its removal. |
| A bridge conflicts with the intended project network | Identify the conflict. Keep foreign attachments and their owners intact. |
| An operation depends on a failed acquisition or network | Stop the dependent work. Complete independent branches and retain their individual errors. |

## Handover and interruption

A candidate is addressed by ID while its final name belongs to its predecessor. Stage startup files before promotion. When both generations can run together, leave the old one serving while the new one starts. An exclusive port or a common writable volume may require a stop first. This can interrupt service. A PostgreSQL server and its pooler form a replacement group.

A later controller reads the native receipts of incomplete work. It can restore a predecessor and its name or finish a completed transition. Keep persistent volumes associated with their original logical owners. Restoring a container does not roll back writes to its volume. A missing volume or a different database cluster needs an explicit recovery decision.

An exec drains its streams and obtains the actual exit status from Docker. A closed input pipe can coexist with further output. An archive transfer must distinguish a missing file, a malformed archive, an interrupted body and a completed transfer. Preserve the supplied mode and ownership when replacing a file.

## Remaining work

A release still needs one immutable artifact set across machines, remote cache accounting, registry retention and platform-specific promotion. Complete plans for conflicting port swaps, cross-host network changes, device identity and volume movement. A configuration hash alone cannot authorize disposal of data, and a healthy candidate behind an unchanged listener cannot establish zero downtime.
