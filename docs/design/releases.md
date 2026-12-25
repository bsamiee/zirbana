# [RELEASES]

What `plan`, `apply`, `rollback`, `destroy` and `delivery` do to a named environment, and what is left when one of them stops halfway. The [CLI](../../cli/README.md) describes the commands and exit statuses, and [deployment](../../crates/infrastructure/deployment/README.md) the library. For this computer, see [development](development.md).

## [01]-[PLANS]

`plan` compares the definition with the recorded state, the machines and the accounts. It changes nothing and blocks nobody. Each change states its reason, the settings that differ, its interruption, its effect on data, its cost and the changes it waits for. The reason tells an edit of the definition (`the declaration changed image`) from a change that somebody made by hand (`schema changed outside the recorded requests`). A rotated secret shows as changed `settings`.

`apply production` does not run the plan you read before. It makes a new one and runs that. To run exactly what you reviewed, save the plan with `--out` and pass the file to `apply --plan`. A saved plan has no expiry date. It is refused, with the address that changed, once one of these differs:
- Definition or version of the engine
- Captured source, image, schema file, host program or setting of a change, secrets included
- Recorded state of an address that the plan touches
- Live databases, daemons and containers, as planning saw them

A saved deployment that stopped halfway can be applied again, as it accepts its own progress. After a saved `rollback` or `destroy` stopped, make a new plan. A saved rollback is compared with the recorded state alone.

| [INDEX] | [NOT_KNOWN]                                                   | [PLAN_SHOWS]                           |
| :-----: | :------------------------------------------------------------ | :------------------------------------- |
|  [01]   | Schema change on a managed or a stopped server                | Interruption `unknown`                 |
|  [02]   | What a release task does to data                              | Data `unknown`                         |
|  [03]   | Price of disks, snapshots, images, addresses and NAT gateways | Cost `unknown`, and an `unknown` total |
|  [04]   | Charges of what already runs                                  | Nothing, `cost` reports them           |
|  [05]   | Whether an image builds and its processes become ready        | Nothing, `apply` finds out             |
|  [06]   | Machine, account or price that does not answer                | `unresolved`, and it cannot be saved   |

When something is unresolved, `apply` still makes each change that does not depend on it. It then removes nothing that left the definition. If somebody deleted a disk, snapshot, image, reserved address or tunnel at its supplier, the plan says so and orders no other. Take its declaration out, run `destroy` to drop the record, then declare it again.

## [02]-[APPLY]

An app is released in this order:
1. Its databases receive the declared schema and its image is built, independently of each other. The old version still serves
2. Release tasks run one after another
3. New copies start beside the old ones. Each must be ready within `keep.ready.within`, 60 seconds by default
4. The proxy switches to the new copies. Connections to the old ones get `keep.stop.within` to finish, 10 seconds by default
5. The release is recorded. The old containers stop and stay on their machine for a rollback

All copies of a process start at once, so a machine needs memory for both versions, and a database needs connections for both. Some processes cannot run beside their old copy: one with a stated `port` and no route, one that holds a GPU, and one from an image with a `VOLUME`. There the old copy stops first, and the process is away until the new one is ready. The plan shows this as interruption `service`.

Until step 4, the old version runs on the new schema, and it stays there if a later step fails. Make each schema change work with both versions. Drop a column in the release after the one that stopped reading it.

Each app commits by itself. If one fails, its previous containers and routes come back, and the other apps go on. Its schema change and finished tasks stay. Nothing watches an app after its release: a version that becomes ready and fails later stays until you roll it back.

## [03]-[INTERRUPTION]

Ctrl-C, `SIGTERM` and the end of `timeout` stop a run in order. No further change starts, orders under way get ten seconds to record their reply, and each unreleased app returns to its previous version. A run that is killed, or that loses its power or terminal, cannot do this. Start long ones in `tmux` or on a runner.

| [INDEX] | [PART]                  | [LEFT_BEHIND]                | [NEXT_APPLY]                                      |
| :-----: | :---------------------- | :--------------------------- | :------------------------------------------------ |
|  [01]   | Finished change         | Stands, with its record      | Leaves it alone                                   |
|  [02]   | Order at a supplier     | Recorded before it was sent  | Finds the object and continues                    |
|  [03]   | Schema change           | Committed statements         | Compares again and runs the rest                  |
|  [04]   | Release task            | Its container, which runs on | Waits for it and records the result               |
|  [05]   | Copies of a killed run  | Both versions can run        | Keeps the ready ones, or replaces them            |
|  [06]   | Routes of a killed run  | One version, old or new      | Continues, or returns them before another release |
|  [07]   | Process without overlap | Can be down after a kill     | Starts it                                         |

Run `apply` again to continue, also after an edit of the definition. If you cannot apply yet, `state repair` completes or undoes container replacements that were cut off and asks suppliers about open orders. It orders nothing.

### [03.1]-[RELEASE_TASKS]

A release task runs once for each release of its app. Any change of the app makes a release, even a rotated secret or another machine, so write tasks that can run again.

A failed task keeps its result, and the next `apply` reports that failure without running the task. Change the app, or allow another attempt with [`state settle`](../../cli/README.md#041-apply_stopped). The same command helps when `apply` says that the container of a task is gone and its effects are unknown. Look at the data before you use it.

### [03.2]-[LOST_REPLIES]

The engine records each order before it sends it. If the reply is lost, the next `apply` looks for an object with the mark or name of that order and continues with it. When the supplier shows none, the answer depends on the supplier:
- Google Cloud, Azure, and for 24 hours EC2 instances and EBS volumes. The order goes out again, and they make no second object
- DigitalOcean, Hostinger and other AWS objects. `apply` reports an unknown outcome and orders nothing more at that address

In the second case, look for the object at the supplier and [record what you find](../../cli/README.md#043-order_without_answer).

## [04]-[CLAIMS_AND_STATE]

A command that changes an environment first claims the addresses it writes. If another run holds one of them, the command does not wait. It stops with status 75 and names the address and the holder. Runs for different apps proceed side by side, on one database server too, unless one of them gives that server a new database, queue, stream or extension. `apply` without apps claims the whole environment.

With state in local files, a claim ends with its process. In a shared store, a run renews its claim every 20 seconds, and the claim ends a minute after the last renewal. A killed run therefore blocks its addresses for up to a minute, and the next run then takes over by itself. A laptop that slept until then can record nothing more and stops with status 75.

[`state unlock`](../../cli/README.md#042-another_run_holds_an_address) ends a claim at once. Make sure that its program has ended. Its writes to the state are refused from then on, but a request that it already sent to a machine or supplier takes effect.

State holds the generated passwords of databases, the owner of each object and every release. The machines cannot replace it. Without its state, the engine refuses to start a server on an existing volume, and `adopt` refuses an object that carries the mark of a lost order. Backups of databases do not contain the state, so turn on versioning in the bucket that holds it. [Stores](definition.md#05-stores)

## [05]-[ROLLBACK]

`rollback production` plans the return to the release before the present one, or to the last complete one while a release is unfinished. `--apply` runs it. `--to` takes the ID of a release from `state history`, or of the release of one app from `state inspect`. A rollback makes a release of its own, so a second one goes forward again.

| [INDEX] | [PART]                                                         | [COMES_FROM]                      |
| :-----: | :------------------------------------------------------------- | :-------------------------------- |
|  [01]   | Image, processes, plain settings, overrides, placement, routes | Chosen release                    |
|  [02]   | Secrets                                                        | Secret store, with today's values |
|  [03]   | Machines, networks, services, `protect`                        | Definition in your checkout       |
|  [04]   | Schema, rows, queues, files, effects of tasks                  | Stay as they are                  |
|  [05]   | App that the chosen release did not have                       | Removed, and its data stays       |

The definition keeps the newer version, so the next `apply` or push releases it again. Revert the commit as well.

A rollback names the cause and changes nothing in these cases:
- Release task of an app ran after that release. As each release runs its tasks, an app with one can hardly ever go back
- Database had another schema in that release
- Database, bucket or queue of that release was renamed or removed
- Neither the machine nor the `registry` has the image

In the first two cases, check out the earlier source and `apply` it as a new release. That runs its tasks again and returns the schema, where dropping what was added needs `structure.allow`. To return the data itself, see [backups](backup-and-movement.md).

The state keeps every release, so the images decide how far you can go back. Each machine keeps the containers and images of the running release and of the one it replaced. That is one step, and a new machine has none. With a [`registry`](builds.md#04-delivery), you can return to each release that still has its image there.

## [06]-[DELIVERY]

`zirbana delivery` applies a GitHub branch and gives pull requests a preview.

```ts
import { app, backend, environment, files, machine, ssh } from 'zirbana';
import { github } from 'zirbana/github';

const host = ssh({ host: '203.0.113.7', user: 'deploy' });
const production = environment('production', machine('web', host));
const staging = environment('staging', machine('edge', host));

export default backend('shop', app('site', files('./public')), production, staging, {
    delivery: github.delivery(production, { runner: 'self-hosted', preview: { environment: staging, lifetime: '7d' } }),
});
```

`zirbana delivery pipeline` prints the workflow for `.github/workflows`. Its runner needs `zirbana`, access to the machines and the credentials of the state and accounts. The workflow can only read the repository and its pull requests, so the result stands in the log of its job.

| [INDEX] | [EVENT]                                           | [EFFECT]                                                           |
| :-----: | :------------------------------------------------ | :----------------------------------------------------------------- |
|  [01]   | Push to the production branch                     | Applies the head of the branch, with every app                     |
|  [02]   | Pull request opened or updated                    | Applies its preview                                                |
|  [03]   | Pull request closed                               | Removes its preview. After a merge, applies the head of the branch |
|  [04]   | `drift` schedule, or every 5 minutes for previews | Compares production with its last delivery, removes ended previews |

Delivery always reads the head of the branch, so a late or repeated event never brings back an older commit. If the branch or the state moves while it prepares, it stops with status 75. After a rollback, the next push releases the head again. The scheduled job succeeds when it finds differences, so read the plan it prints. It fails when the last release was applied by hand, as that names no commit.

### [06.1]-[PREVIEWS]

A preview is an environment `pr-<number>-<hash>` on the machines of its template, here `staging`. It has its own containers, databases and database passwords. The databases start empty, and their seeds run. App secrets are those of the template, and nothing intercepts mail or payments, so give the template test credentials.

The definition comes from the production branch, and the app files and schemas from the pull request. An edit of `backend.ts` therefore shows only after the merge. As a definition is a program that runs with the credentials of the runner, no pull request supplies one, and one from a fork gets no preview.

- Templates hold existing `ssh` machines and self-hosted services. Networks, disks, backups and daemons are refused
- Template with a public route serves one pull request at a time. Another is refused with the number of the first
- Nothing limits how many previews share a machine
- Preview ends when its pull request closes or moves to another branch, or `lifetime` after the pull request was opened
- Its database volumes stay on the machine, where a reopened pull request finds them. `docker volume ls --filter name=.pr-` lists them

## [07]-[REMOVAL]

Take a declaration out of the definition to remove it. An `apply` for the whole environment removes what can be made again, once it has read every machine and placed every app. `destroy` removes the rest, and data only when you name it.

| [INDEX] | [NO_LONGER_DECLARED]                      | [APPLY]                       | [DESTROY]                    |
| :-----: | :---------------------------------------- | :---------------------------- | :--------------------------- |
|  [01]   | App, container                            | Removed                       | Removed                      |
|  [02]   | Daemon                                    | Removed                       | Only with `--workloads`      |
|  [03]   | Database, bucket, key-value store         | Stays. An unused server stops | With `--delete`              |
|  [04]   | Public DNS name                           | Stays                         | Removed                      |
|  [05]   | Network, subnet, tunnel, reserved address | Stays                         | Removed                      |
|  [06]   | Managed server, disk, snapshot, image     | Stays                         | With `--delete`              |
|  [07]   | Machine at a provider                     | Stays, and costs money        | With `retireMachine`         |
|  [08]   | Object under `existing`                   | Forgotten, never touched      | Never touched                |
|  [09]   | Object under `adopt`                      | Stays                         | With `--delete`              |
|  [10]   | Object under `protect`                    | Stays                         | Stays until `protect` is off |

An object that something else needs stays, and `destroy` names what needs it. `--delete` is final, as Zirbana makes no copy first.

To remove a provider machine, add `retireMachine(host, capacity, id, { storage: 'delete' })` to the environment in place of the machine and run `destroy`. It is refused while an app or the proxy uses the machine, and with `delete` also while a recorded database volume is on it. Without `storage`, the disks stay. DigitalOcean and Incus always delete the root disk, so they need `delete`.

`destroy --workloads` removes all containers, their networks, the daemons and the public DNS names of an environment, declared or not. Machines, managed servers and volumes stay, and the next `apply` starts everything again on the same data.

To close an environment for good, take out its apps, delete their data and retire its machines, in this order. Take `environment(...)` itself out last. No command can reach an environment that the definition does not name, and nothing reports what still runs there.

`destroy` refuses while a release is unfinished, so finish that with `apply` first. After an interruption, run the same `destroy` command again. It reports what is already gone and removes the rest.

## [08]-[NOT_BUILT]

- Traffic by weight, or between two full sets. An inconclusive measurement keeps its share, as going on and going back both need evidence
- GitLab and Forgejo. Both take the definition from the production branch, as it runs with the credentials of the runner
- Rules for cost, region and retention. They judge objects that stay beside those that change, and a missing price never counts as free
