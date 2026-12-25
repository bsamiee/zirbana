# [PROCESSES]

Apps run processes, which serve until a release replaces them, and tasks, which run once and end. Both are containers of Docker Engine, on your computer and on the machines of an environment. Daemons are programs that systemd or launchd runs on the host itself. The [Docker](../../crates/containers/docker/README.md) and [supervisor](../../crates/hosts/service-manager/README.md) packages do the same work without a Zirbana project.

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

| [INDEX] | [FIELD]            | [DEFAULT]                  | [EFFECT]                                               |
| :-----: | :----------------- | :------------------------- | :----------------------------------------------------- |
|  [01]   | `entry`            | Command of source, image   | Program and its arguments                              |
|  [02]   | `port`             | 8787 for `files`           | Port to listen on, which the program reads from `PORT` |
|  [03]   | `keep.ready`       | [Readiness](#02-readiness) | Check that decides when a new copy gets requests       |
|  [04]   | `keep.stop.signal` | Signal of image or `TERM`  | First signal when a copy has to stop                   |
|  [05]   | `keep.stop.within` | 10 seconds                 | Time for connections to end, and again for the program |
|  [06]   | `run`              | `continuous`               | `release` and `{ seed: 'db' }` make it a task          |
|  [07]   | `timeout`          | No limit                   | Time a task may run before it is killed and has failed |
|  [08]   | `memory`, `cpus`   | No limit                   | Limit of each copy, which placement reserves           |
|  [09]   | `gpus`             | None                       | GPUs of each copy                                      |
|  [10]   | `timeout`          | No limit                   | Time for one run of a [task](#04-tasks)                |

`cpus` takes fractions down to a thousandth, such as `0.5`. `memory`, `cpus` and `gpus` in a `place` rule replace those of the process in that environment.

One copy runs unless `place` states `replicas`. `replicas: 'each'` runs one copy on every machine the rule allows. Tasks always run as one.

With a route, requests from outside come through the proxy alone. Without one, a process that states a `port` is reached at `127.0.0.1:<port>` on its machine, where its first copy answers. Queue workers need neither port nor route.

In a named environment, a path that the image declares as `VOLUME` is kept in a Docker volume for each copy, and the next version of that copy finds the files again. When a copy moves to another machine, it starts with an empty volume.

## [02]-[READINESS]

Routes send requests to a new copy once it is ready.

| [INDEX] | [READY]                    | [PASSES]                                  | [AFTERWARDS]                |
| :-----: | :------------------------- | :---------------------------------------- | :-------------------------- |
|  [01]   | `{ http: '/health' }`      | Request to `port` gets a status below 400 | Not asked after the release |
|  [02]   | `{ tcp: 8080 }`            | Port accepts a connection                 | Not asked after the release |
|  [03]   | `{ exec: ['./ready.sh'] }` | Command in the container exits with 0     | Docker repeats it           |
|  [04]   | Nothing, image has a check | Check of the image passes                 | Docker repeats it           |
|  [05]   | Nothing, with a `port`     | Port accepts a connection                 | Not asked after the release |
|  [06]   | Nothing, without a `port`  | Program started                           | Not asked after the release |

State `ready` for each process that has to load something before it can answer. With a `port` alone, a copy gets requests as soon as that port accepts a connection. A worker without a port counts as ready once it runs, also when it ends right after. To ask on another port, write it before the path, as in `:9100/health`. Requests and connections reach the container through its network address, which a program that listens on `127.0.0.1` alone does not answer.

Copies have 60 seconds to become ready, or what `ready` states as `within`. When a copy starts beside its predecessor, its first exit ends the attempt. Where no older copy runs beside it, Docker restarts the program until the time is over. `apply` reports the last answer of the check, or the exit status and the last lines the program printed.

Readiness decides about the start alone. If a copy hangs later, it stays in the route, and a failed Docker check restarts nothing. Let a program that cannot continue exit, as [an exit is what restarts it](#06-restarts_and_reboots).

## [03]-[HANDOVER]

Releases start all new copies of an app at the same time, each beside the one it replaces, so the machine needs memory for both.

1. Tasks of the app run to their end, then new copies start
2. Once every process is ready, the proxy checks that it reaches the new copies and sends them all new requests
3. Old copies finish requests under way. The proxy waits for their connections, for `keep.stop.within` at most
4. Connections of other processes have `keep.stop.within` to end. Each old copy then gives up its names in the network
5. Each old copy gets the stop signal, and is killed if it still runs after `keep.stop.within`
6. Stopped containers stay on their machine for a [rollback](releases.md#05-rollback)

Each wait ends early when nothing is connected. With the default of 10 seconds, a slow request has 20 seconds before the signal and 30 before the kill. Set `within` to the longest request or job that has to finish. Workers without a port get the signal as soon as the release is complete, and have that time for the job they hold. In a container, Linux ignores `TERM` for a program that does not handle it, and only the kill ends it.

Both versions work at the same time, and have to accept the same data, jobs and calls. Queue workers of both take jobs. When another process calls this one by its name on the machine, it reaches the new copy as soon as that is ready, before the release is complete. With more than one copy, it reaches old and new ones until the old ones give up their names. A process runs only on machines where each process it calls has a copy.

When both versions need the same thing, the old copy stops first, and the process is away until the new one is ready:
- `port` without a route, as one program at a time can listen on `127.0.0.1:<port>`. Only the first copy has it
- GPU that the new copy needs
- Volume that the image declares

Old copies then get their stop signal at once, and nobody waits for their connections.

`plan` prints `interruption: service` for each new version of a process that states `port` or `gpus`, also when its route keeps it reachable. For any other it prints `connections`, also when a volume of the image stops the old copy. New values of `memory` and `cpus` go to the running container. Removing one of them replaces the copy.

When a task fails, or a copy does not become ready or cannot be reached by the proxy, the app returns to its previous version. Its routes lead to the old copies again, the new ones are removed, and an old copy that had to stop is started. Other apps complete their release, except those that call this one. First versions have nothing to return to, and their ready copies run on until the next `apply` continues. `up` replaces copies the same way, but keeps no stopped version and signals the old copy at once.

## [04]-[TASKS]

Tasks run in the new image, after the [schema](postgresql.md#03-declarative_schema) is applied and while the previous version serves. All tasks of an app run one after another in the order of their names, seeds included.

`release` tasks run once for each release of their app. Any change to the app's definition, source, image, schema files, settings, secrets, routes, overrides or machines makes a new release. Rotating a secret runs the task again, and so does returning to an earlier definition. The task also runs again once a database, bucket or key-value store of the app was deleted and created again, as the new one is empty. If a task failed and you return to the definition before it, the finished task of that definition does not run again. Write the task to do no harm when it repeats. In `up`, it runs again when its image, declaration, settings or one of its databases changed.

`seed` tasks run once, after Zirbana created the database they name. A database under `existing` or `adopt` is never seeded, nor is one that was there before the seed was declared. If a database is deleted and created again, the seed runs again.

Tasks that run longer than their `timeout` are killed and count as failed. Without one they have no limit. When you stop `apply`, or its `--timeout` ends it, the task runs on in its container, and its time goes on.

| [INDEX] | [EARLIER_TASK]        | [NEXT_APPLY]                                             |
| :-----: | :-------------------- | :------------------------------------------------------- |
|  [01]   | Runs                  | Waits for it and takes its result                        |
|  [02]   | Runs, older release   | Waits for its end, then runs the task of the new release |
|  [03]   | Failed                | Reports the same failure and runs nothing                |
|  [04]   | Failed, older release | Runs the task of the new release                         |
|  [05]   | Container is gone     | Refuses, as nobody knows what the task did               |

`apply` does not repeat a failed task, which can have done half of its work. The error holds the exit status and the last ten lines of output, and the container stays until the app's next release. After a success, the container is removed at once with its output. A corrected task belongs to a new release and runs with it. To run the same one again from its beginning, or after its container is gone, look at what it did and settle its open request:

```sh
zirbana state inspect production
zirbana state settle production 0c9f6d0e-5f0e-4a0b-9d0e-3f8d2c7b1a55 --absent
zirbana apply production
```

Failed seeds hold back every release of their app, also after you corrected them. Once the request is settled, the app is released without that seed, and you load the rows yourself. The next `up` does run a failed task or seed again.

Rollbacks undo nothing a task did, and [refuse to return](releases.md#05-rollback) behind a release task that ran since.

## [05]-[HOST_SUPERVISORS]

Declare a `daemon` for a program that needs the host itself. Machines of an environment and Linux computers run it under systemd, and a Mac runs it under launchd. When the supervisor cannot honor a setting, the definition is refused.

| [INDEX] | [SETTING]               | [SYSTEMD]                            | [LAUNCHD]                    |
| :-----: | :---------------------- | :----------------------------------- | :--------------------------- |
|  [01]   | `keep.ready: 'notify'`  | Waits for program's own notification | Refused                      |
|  [02]   | `keep.attempts`         | Stops after that many starts         | Refused                      |
|  [03]   | `keep.stop.signal`      | Any                                  | `TERM`                       |
|  [04]   | `after`                 | Daemons of the same scope            | Refused                      |
|  [05]   | `limits.memory`, `cpus` | Enforced                             | Refused                      |
|  [06]   | `limits.files`          | Enforced                             | User scope                   |
|  [07]   | `logs`                  | Refused, the journal keeps them      | Size and number of log files |

One daemon runs on one machine. In a named environment it runs as `root`, unless `user` names another, and starts at boot. On your computer it runs as you and starts at login. Keep the system scope on servers. There, a daemon with `scope: 'user'` stops with the last session of its user and does not start at boot.

Daemons have no second copy during a change. A new unit, variable or uploaded program stops the running one and starts the new one, and `plan` prints `interruption: service`. When the new one does not start or become ready in time, the previous unit and program return and start again. Daemons named in `after` start first, and one that fails holds back those that name it. Apps do not wait for daemons. HTTP checks of a daemon state their port, as in `:7000/health`, and ask `localhost`.

Plans read each unit and its program on the host. Changes say whether the process runs, which settings and variables differ, and the digest of the installed program. If a daemon already matches, it runs on, and `apply` only records it when nothing did before. The outbox relay and the backup timer of a machine are read the same way. When files of others override a unit, as `systemctl edit` writes them, the plan names those files and `apply` leaves that daemon alone. After you update a program that the host itself supplies, run [`daemon restart`](../../cli/README.md), as no plan notices the update.

When nothing declares a daemon any more, it is stopped, and its unit, variables and uploaded program are removed. Files it wrote elsewhere stay.

## [06]-[RESTARTS_AND_REBOOTS]

| [INDEX] | [WORKLOAD]        | [AFTER_EXIT]                                         | [AFTER_REBOOT]                              |
| :-----: | :---------------- | :--------------------------------------------------- | :------------------------------------------ |
|  [01]   | Process           | Starts again after 100 ms, doubling up to one minute | Starts with Docker                          |
|  [02]   | Task              | Stays ended                                          | Stays ended                                 |
|  [03]   | Container         | Like a process                                       | Starts with Docker                          |
|  [04]   | Daemon, `systemd` | After a failure, 1 second doubling up to 32          | Starts at boot, or at login in user scope   |
|  [05]   | Daemon, `launchd` | After a failure, every 10 seconds at most            | Starts at login, or at boot in system scope |

Processes start again after every exit, also a successful one, and without limit. Docker goes back to 100 ms once the program ran for ten seconds. Daemons that end with success stay ended until the next boot or login, unless `keep.restart` is `always`. `keep.attempts` counts every start since the last boot or `daemon restart`, however far apart the crashes are.

When a machine restarts, Docker starts everything at once. No task runs, no check is asked and no process waits for its database. Each one has to retry its connections or exit.

Routes lead to the address each copy had when it was released. When a container starts again, Docker can give it another address, or another port if the proxy is on a different machine. If a route fails after a crash or a reboot, run `apply`, which reads the addresses again. `plan` does not show the difference.

Declared containers are replaced like processes, but their old version is removed. Everything declared runs from the end of `apply` or the start of `up`, until its declaration goes or its `lifetime` ends.

## [07]-[NOT_BUILT]

- Scheduled tasks record each due time as a run of its own with status and output, to tell a missed run from a late one
- Draining gets a time of its own beside `keep.stop.within`. Long connections need minutes, a program that ignores its signal does not
- Kubernetes and hosted compute take the same declaration. Plans refuse a setting they cannot enforce, as nobody would notice its loss
- Sandboxes for untrusted code hold no host credential or engine socket. Each request gets a fresh one or a clean snapshot, never a used one
