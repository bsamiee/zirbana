# [PROCESSES]

Apps run processes, which serve until a release replaces them, and tasks, which run once and end. Both are containers of Docker Engine, on your computer and on the machines of an environment. Daemons are programs that systemd or launchd runs on the host itself.

## [01]-[DECLARATIONS]

```ts
import { app, backend, environment, machine, node, place, postgres, ssh } from 'zirbana';

const api = app('api', node('./api'), {
    resources: { db: postgres() },
    processes: {
        web: { entry: ['node', 'server.ts'], port: 8080, keep: { ready: { http: '/health' }, stop: { within: '30s' } } },
        receipts: { entry: ['node', 'receipts.ts'], keep: { stop: { within: '2m' } } },
        reindex: { entry: ['node', 'reindex.ts'], run: 'release' },
        examples: { entry: ['node', 'examples.ts'], run: { seed: 'db' } },
    },
});

const host = machine('web', ssh({ host: '203.0.113.7', user: 'deploy' }));

export default backend('shop', api, environment('production', host, place(api.processes.web, { replicas: 2 })));
```

| [INDEX] | [FIELD]                  | [DEFAULT]                  | [EFFECT]                                               |
| :-----: | :----------------------- | :------------------------- | :----------------------------------------------------- |
|  [01]   | `entry`                  | Command of source, image   | Program and its arguments                              |
|  [02]   | `port`                   | 8787 for `files`           | Port to listen on, which the program reads from `PORT` |
|  [03]   | `keep.ready`             | [Readiness](#02-readiness) | Check that decides when a new copy gets requests       |
|  [04]   | `keep.stop.signal`       | Signal of image or `TERM`  | First signal when a copy has to stop                   |
|  [05]   | `keep.stop.within`       | 10 seconds                 | Time for connections to end, and again for the program |
|  [06]   | `run`                    | `continuous`               | `release` and `{ seed: 'db' }` make it a task          |
|  [07]   | `memory`, `cpus`, `gpus` | None                       | Limit of each copy, which placement reserves           |
|  [08]   | `timeout`                | No limit                   | Time for one run of a [task](#04-tasks)                |

`cpus` takes fractions down to a thousandth, such as `0.5`. `memory`, `cpus` and `gpus` in a `place` rule replace those of the process in that environment.

One copy runs unless `place` states `replicas`. `replicas: 'each'` runs one copy on every machine the rule allows.

With a route, requests from outside come through the proxy alone. Without one, a process that states a `port` is reached at `127.0.0.1:<port>` on its machine, where its first copy answers.

In a named environment, a path that the image declares as `VOLUME` is kept in a Docker volume for each copy. The state records which copy owns which volume on which machine, as it does for [declared containers](#06-restarts_and_reboots) and for the servers of databases, buckets and key-value stores:
- New versions of that copy find the files again, also after a rename of its app through `aliases`
- Copies that were taken away and come back to their machine find them too
- Processes under another name start with empty volumes, also under a name that a renamed app had before
- Volumes of a copy that is placed nowhere stay, and each `plan` names them with their owner
- `plan` refuses to move a copy to another machine, as its files stay behind. To start empty there, `apply` once without that copy first
- `plan` refuses a copy whose volume is gone from its machine. After one `apply` without that copy, it starts empty
- `docker volume rm` on the machine deletes a volume that nothing uses, and the next `apply` forgets it
- `aliases` cannot rename to an address that still has volumes of its own. Commands refuse that definition and change nothing

## [02]-[READINESS]

| [INDEX] | [READY]                    | [PASSES]                                  |
| :-----: | :------------------------- | :---------------------------------------- |
|  [01]   | `{ http: '/health' }`      | Request to `port` gets a status below 400 |
|  [02]   | `{ tcp: 8080 }`            | Port accepts a connection                 |
|  [03]   | `{ exec: ['./ready.sh'] }` | Command in the container exits with 0     |
|  [04]   | Nothing, image has a check | Check of the image passes                 |
|  [05]   | Nothing, with a `port`     | Port accepts a connection                 |
|  [06]   | Nothing, without a `port`  | Program started                           |

State `ready` for each process that has to load something before it can answer. With a `port` alone, a copy gets requests as soon as that port accepts a connection. A worker without a port counts as ready once it runs, also when it ends right after. To ask on another port, write it before the path, as in `:9100/health`. Requests and connections reach the container through its network address, which a program that listens on `127.0.0.1` alone does not answer. A copy that starts beside its predecessor can get another address once it is ready, and its program runs on, so let it listen on every address and never on the one it read at its start.

Copies have 60 seconds to become ready, or what `ready` states as `within`. When a copy starts beside its predecessor, its first exit ends the attempt. Where no older copy runs beside it, Docker restarts the program until the time is over.

Readiness decides about the start alone. Nobody repeats HTTP and TCP checks after the release, and a command that Docker repeats restarts nothing when it fails. Copies that hang later stay in the route. Let a program that cannot continue exit, as [an exit is what restarts it](#06-restarts_and_reboots).

## [03]-[HANDOVER]

Releases start all new copies of an app at the same time, each beside the one it replaces, so the machine needs memory for both.

1. Tasks of the app run to their end, then new copies start
2. Once every process is ready, the proxy checks that it reaches the new copies and sends them all new requests
3. Old copies finish requests under way. The proxy waits for their connections, for `keep.stop.within` at most
4. Connections of other processes have `keep.stop.within` to end. Each old copy then gives up its names in the network
5. Each old copy gets the stop signal, and is killed if it still runs after `keep.stop.within`
6. Stopped containers stay on their machine for a [rollback](releases.md#05-rollback)

Each wait ends early when nothing is connected. With the default of 10 seconds, a slow request has 20 seconds before the signal and 30 before the kill. Set `within` to the longest request or job that has to finish. Workers without a port get the signal as soon as the release is complete, and have that time for the job they hold. In a container, Linux ignores `TERM` for a program that does not handle it, and only the kill ends it.

Both versions work at the same time, and have to accept the same data, jobs and calls. Queue workers of both take jobs. When another process calls this one by its name on the machine, it reaches the new copy as soon as that is ready, before the release is complete. A process runs only on machines where each process it calls has a copy.

When both versions need the same thing, the old copy stops first, and the process is away until the new one is ready:
- `port` without a route, as one program at a time can listen on `127.0.0.1:<port>`
- GPU that the new copy needs
- Volume that the image declares

Old copies then get their stop signal at once, and nobody waits for their connections.

`plan` does not tell these cases apart. It prints `interruption: service` for each new version of a process that states `port` or `gpus`, also when its route keeps it reachable. For any other it prints `connections`, also when a volume of the image stops the old copy. New values of `memory` and `cpus` go to the running container. Removing one of them replaces the copy.

When a task fails, or a copy does not become ready or cannot be reached by the proxy, the app returns to its previous version. Its routes lead to the old copies again, the new ones are removed, and an old copy that had to stop is started. Other apps complete their release, except those that call this one. First versions have nothing to return to, and their ready copies run on until the next `apply` continues.

## [04]-[TASKS]

Tasks run in the new image, after the [schema](postgresql.md#03-declarative_schema) is applied and while the previous version serves. All tasks of an app run one after another in the order of their names, seeds included.

`release` tasks run once for each release of their app. Whatever changes the app makes a new release, also a rotated secret, a changed route or machine, and the return to an earlier definition. The task also runs again once a database, bucket or key-value store of the app was deleted and created again, as the new one is empty. If a task failed and you return to the definition before it, the finished task of that definition does not run again. Write the task to do no harm when it repeats. In `up`, it runs again when its image, declaration, settings or one of its databases changed.

`seed` tasks run once, after Zirbana created the database they name. A database under `existing` or `adopt` is never seeded, nor is one that was there before the seed was declared. If a database is deleted and created again, the seed runs again.

Tasks that run longer than their `timeout` are killed and count as failed. Without one they have no limit. When you stop `apply`, or its `--timeout` ends it, the task runs on in its container, and its time goes on.

| [INDEX] | [EARLIER_TASK]    | [NEXT_APPLY]                                                                   |
| :-----: | :---------------- | :----------------------------------------------------------------------------- |
|  [01]   | Runs              | Waits for its end and takes the result. A newer release then runs its own task |
|  [02]   | Failed            | Reports the same failure and runs nothing. A newer release runs its own task   |
|  [03]   | Container is gone | Refuses, as nobody knows what the task did                                     |

`apply` does not repeat a failed task, which can have done half of its work. Its container stays with its output until the app's next release. After a success, both are removed at once. [`repeat`](../../cli/README.md#041-apply_stopped) shows when the failed task started, on which machine, how it ended and the last 100 lines it printed. With `--apply` it runs the task again from its beginning, as the definition states it now, and releases the app. It takes a task that failed or lost its container. One that is due, runs or ended with success is refused, as a second run could do the same work twice.

`repeat --out` saves that decision for `apply --plan`, without the output, which can hold credentials. The file is refused once the task ran again.

Failed seeds hold back every release of their app, also after you corrected them. `repeat` runs the seed as it is declared then. To load the rows yourself, take the seed out of the definition. The next `up` runs a failed task or seed again by itself. To turn a failed task into a process that serves, [settle its request](../../cli/README.md#043-order_without_answer) first.

When the app moved to another machine, `apply` looks for the earlier task on the machine where it started, and waits there if it still runs. If that machine does not answer and nobody knows how the task ended, `apply` and `repeat` refuse, as it can still run. Once that machine is gone for good, [settle the request](../../cli/README.md#043-order_without_answer) with `--absent`. The next `apply` then runs the task and waits for no earlier one.

## [05]-[HOST_SUPERVISORS]

Declare a `daemon` for a program that needs the host itself. Machines of an environment and Linux computers run it under systemd, and a Mac runs it under launchd.

Definitions are refused when they ask for what the supervisor cannot do:
- On a Mac: `keep.ready: 'notify'`, `keep.attempts`, `after` and a stop signal other than `TERM`
- On a Mac: `limits.memory`, `limits.cpus`, and `limits.files` in system scope
- On Linux: `logs`, as the journal keeps them

One daemon runs on one machine. In a named environment it runs as `root`, unless `user` names another, and starts at boot. On your computer it runs as you and starts at login. Keep the system scope on servers. There, a daemon with `scope: 'user'` stops with the last session of its user and does not start at boot.

On a Linux computer without a systemd of the user, as in most containers, `apply` installs your daemons, warns and starts none. The same happens under another `HOME` than the one of that systemd.

Daemons have no second copy during a change. A new unit, variable or uploaded program stops the running one and starts the new one, and `plan` prints `interruption: service`. When the new one does not start or become ready in time, the previous unit and program return and start again. Daemons named in `after` start first, and one that fails holds back those that name it. Apps do not wait for daemons. HTTP checks of a daemon state their port, as in `:7000/health`, and ask `localhost`.

When files of others override a unit, as `systemctl edit` writes them, the plan names those files and `apply` leaves that daemon alone. After you update a program that the host itself supplies, run [`daemon restart`](../../cli/README.md), as no plan notices the update.

Named environments reserve the names `outbox-relay` and `backup` for the outbox relay and the backup timer of a machine. `daemon status` takes them too.

When nothing declares a daemon any more, `apply` removes it with its uploaded program. Files it wrote stay.

## [06]-[RESTARTS_AND_REBOOTS]

| [INDEX] | [WORKLOAD]        | [AFTER_EXIT]                                         | [AFTER_REBOOT]                              |
| :-----: | :---------------- | :--------------------------------------------------- | :------------------------------------------ |
|  [01]   | Process           | Starts again after 100 ms, doubling up to one minute | Starts with Docker                          |
|  [02]   | Task              | Stays ended                                          | Stays ended                                 |
|  [03]   | Container         | Like a process                                       | Starts with Docker                          |
|  [04]   | Daemon, `systemd` | After a failure, 1 second doubling up to 32          | Starts at boot, or at login in user scope   |
|  [05]   | Daemon, `launchd` | After a failure, every 10 seconds at most            | Starts at login, or at boot in system scope |

Processes start again after every exit, also a successful one, and without limit. Daemons that end with success stay ended until the next boot or login, unless `keep.restart` is `always`. `keep.attempts` counts every start since the last boot or `daemon restart`, however far apart the crashes are.

When a machine restarts, Docker starts everything at once. No task runs, no check is asked and no process waits for its database. Each one has to retry its connections or exit.

Routes lead to the address each copy had when it was released. When a container starts again, Docker can give it another address, or another port if the proxy is on a different machine. If a route fails after a crash or a reboot, run `apply`, which reads the addresses again. `plan` does not show the difference.

Declared containers are replaced like processes, but their old version is removed. Everything declared runs from the end of `apply` or the start of `up`, until its declaration goes or its `lifetime` ends.

What the image of a declared container keeps under `VOLUME` belongs to that container:
- New versions find the files again, and so does the container after a rename through `aliases`
- Without its declaration, the volumes stay on the machine. Declare it again to get them back
- In a named environment, each `plan` names volumes that no declaration uses, with their owner
- Containers under a name that a renamed one had before start with empty volumes
- `plan` refuses to move a container with volumes to another machine. To start empty there, `apply` once without it, or give it another name
- `plan` refuses a container whose volume is gone from its machine. After one `apply` without it, the container starts empty
- On your computer, `up` and `apply` warn about a volume that is gone, and the container starts empty at once
- With a `lifetime`, the volumes go with the container, and a rename keeps the time that is left
- Volumes from before a container had a `lifetime` stay, as they do without its declaration

## [07]-[NOT_BUILT]

- Kubernetes and hosted compute take the same declaration. Plans refuse a setting they cannot enforce, as nobody would notice its loss
- Sandboxes for untrusted code hold no host credential or engine socket. Each request gets a fresh one or a clean snapshot, never a used one
