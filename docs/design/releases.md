# [RELEASES]

What `plan`, `apply`, `rollback`, `destroy` and `delivery` do to a named environment, and what is left when one of them stops halfway. [CLI](../../cli/README.md) describes the commands and exit statuses, and [deployment](../../crates/infrastructure/deployment/README.md) the library. For this computer, see [development](development.md).

## [01]-[PLANS]

`plan` compares the definition with the recorded state, the machines and the accounts. It changes nothing and blocks nobody. Each change states its reason, the settings that differ, its interruption, its effect on data, its cost and the changes it waits for. Reasons tell an edit of the definition (`the declaration changed image`) from a change that somebody made by hand (`schema changed outside the recorded requests`). Rotated secrets show as changed `settings`.

`apply production` does not run the plan you read before. It makes a new one and runs that. To run exactly what you reviewed, save the plan with `--out` and pass the file to `apply --plan`. Saved plans have no expiry date. One is refused, with the address that changed, once one of these differs:
- Definition or version of the engine
- Captured source, image, schema file, host program or setting of a change, secrets included
- Recorded state of an address that the plan touches
- Live databases, daemons and containers, as planning saw them

Saved deployments and removals that stopped halfway can be applied again, as they accept their own progress. Saved rollbacks are compared with the recorded state alone. After one stopped, make a new plan.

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

Apps are released in this order:
1. Its databases receive the declared schema and its image is built, independently of each other. Its old version still serves
2. Release tasks run one after another
3. New copies start beside the old ones. Each must be ready within `keep.ready.within`, 60 seconds by default
4. Proxies switch to the new copies. Connections to the old ones get `keep.stop.within` to finish, 10 seconds by default
5. State records the release. Old containers stop and stay on their machine for a rollback

Machines need memory for both versions, and databases need connections for both. Processes that cannot run beside their old copy are away during the change. [Handover](processes.md#03-handover) says which ones that are, as the plan prints interruption `service` for others too.

Until step 4, the old version runs on the new schema, and it stays there if a later step fails. Make each schema change work with both versions. Drop a column in the release after the one that stopped reading it.

Each app commits by itself. If one fails, its previous containers and routes come back, and the other apps go on. Its schema change and finished tasks stay. Nothing watches an app after its release: a version that becomes ready and fails later stays until you roll it back.

## [03]-[INTERRUPTION]

Ctrl-C, `SIGTERM` and the end of `timeout` stop a run in order. No further change starts, orders under way get ten seconds to record their reply, and each unreleased app returns to its previous version. Runs that are killed, or lose their power or terminal, cannot do this. Start long ones in `tmux` or on a runner.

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

Release tasks that failed, or lost their container, are not repeated by themselves. [Tasks](processes.md#04-tasks) says how to continue.

If the reply to an order is lost, the next `apply` looks for an object with the mark or name of that order and continues with it. When there is none, it orders again only at [suppliers that make no second object](providers.md#04-lost_replies). Elsewhere it reports an unknown outcome and waits until you [record what you find](../../cli/README.md#043-order_without_answer) there.

## [04]-[CLAIMS_AND_STATE]

Commands that change an environment first claim the addresses they write. If another run holds one of them, the command does not wait. It stops with status 75 and names the address and the holder. Runs for different apps proceed side by side, on one database server too, unless one of them gives that server a new database, queue, stream or extension. `apply` without apps claims the whole environment.

With state in local files, a claim ends with its process. In a shared store, a run renews its claim every 20 seconds, and the claim ends a minute after the last renewal. Killed runs therefore block their addresses for up to a minute, and the next run then takes over by itself. Laptops that slept until then can record nothing more, and the command stops with status 75.

[`state unlock`](../../cli/README.md#042-another_run_holds_an_address) ends a claim at once. Make sure that its program has ended. Its writes to the state are refused from then on, but a request that it already sent to a machine or supplier takes effect.

State holds the generated passwords of databases, the owner of each object and every release. Machines cannot replace it. Without its state, the engine refuses to start a server on an existing volume, and `adopt` refuses an object that carries the mark of a lost order. Backups of databases do not contain the state, so turn on versioning in the bucket that holds it. [Stores](definition.md#05-stores)

## [05]-[ROLLBACK]

`rollback production` plans the return to the release before the present one, or to the last complete one while a release is unfinished. `--apply` runs it. `--to` takes the ID of a release from `state history`, or of the release of one app from `state inspect`. Rollbacks make a release of their own, so a second one goes forward again.

| [INDEX] | [PART]                                                         | [COMES_FROM]                      |
| :-----: | :------------------------------------------------------------- | :-------------------------------- |
|  [01]   | Image, processes, plain settings, overrides, placement, routes | Chosen release                    |
|  [02]   | Secrets                                                        | Secret store, with today's values |
|  [03]   | Machines, networks, services, `protect`                        | Definition in your checkout       |
|  [04]   | Schema, rows, queues, files, effects of tasks                  | Stay as they are                  |
|  [05]   | App that the chosen release did not have                       | Removed, and its data stays       |

Your definition keeps the newer version, so the next `apply` or push releases it again. Revert the commit as well.

Rollbacks name the cause and change nothing in these cases:
- Release task of the returning app ran after that release, also when it failed or left the definition since
- Database had another schema in that release
- Database, bucket or queue of that release was renamed or removed
- Neither the machine nor the `registry` has the image

As each release runs its tasks, an app with one can hardly ever go back. Rollbacks look at the apps that move, or at every app when one is removed or none moves. A task whose last run finished for the same contents and data does not run again. After a task or a schema change, check out the earlier source and `apply` it as a new release. That runs its tasks again and returns the schema, where dropping what was added needs `structure.allow`. To return the data itself, see [backups](backup-and-movement.md).

State keeps every release, so the images decide how far you can go back. Each machine keeps the containers and images of the running release and of the one it replaced. That is one step, and a new machine has none. With a [`registry`](builds.md#04-delivery), you can return to each release that still has its image there.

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

`zirbana delivery pipeline` prints the workflow for `.github/workflows`. Its runner needs `zirbana`, access to the machines and the credentials of the state and accounts. That workflow can only read the repository and its pull requests, so the result stands in the log of its job.

| [INDEX] | [EVENT]                                           | [EFFECT]                                                           |
| :-----: | :------------------------------------------------ | :----------------------------------------------------------------- |
|  [01]   | Push to the production branch                     | Applies the head of the branch, with every app                     |
|  [02]   | Pull request opened or updated                    | Applies its preview                                                |
|  [03]   | Pull request closed                               | Removes its preview. After a merge, applies the head of the branch |
|  [04]   | `drift` schedule, or every 5 minutes for previews | Compares production with its last delivery, removes ended previews |

Delivery always reads the head of the branch, so a late or repeated event never brings back an older commit. If the branch or the state moves while it prepares, it stops with status 75. After a rollback, the next push releases the head again.

Scheduled runs compare production with the commit of its last release, or with the head of the branch when that release names none, as after an `apply` by hand. They print the plan and change nothing in production. When the plan has changes, the job fails with status 65, the commit and the addresses that differ. When the plan is incomplete, for example because a machine does not answer, the job fails with status 69 and names no difference, as such a plan also has changes for what it could not read.

### [06.1]-[PREVIEWS]

Previews are environments named `pr-<number>-<hash>` on the machines of their template, here `staging`. Each has its own containers, databases and database passwords. Its databases start empty, and their seeds run. App secrets are those of the template, and nothing intercepts mail or payments, so give the template test credentials.

Definitions come from the production branch, and the app files and schemas from the pull request. Edits of `backend.ts` therefore show only after the merge. As a definition is a program that runs with the credentials of the runner, no pull request supplies one, and one from a fork gets no preview.

- Templates hold existing `ssh` machines and self-hosted services. Networks, disks, backups and daemons are refused
- Template with a public route serves one pull request at a time. Another is refused with the number of the first
- Nothing limits how many previews share a machine
- Preview ends when its pull request closes or moves to another branch, or `lifetime` after the pull request was opened
- Its database volumes stay on the machine, where a reopened pull request finds them. `docker volume ls --filter name=.pr-` lists them
- Images built for it stay too, and fill the disk until you delete them. `docker image ls 'zirbana/*.pr-*/*'` lists them

## [07]-[REMOVAL]

Take a declaration out of the definition to remove it. `apply` for the whole environment removes what can be made again, once it has read every machine and placed every app. `destroy` removes the rest, and data only when you name it.

| [INDEX] | [NO_LONGER_DECLARED]                      | [APPLY]                    | [DESTROY]                    |
| :-----: | :---------------------------------------- | :------------------------- | :--------------------------- |
|  [01]   | App, container                            | Removed                    | Removed                      |
|  [02]   | Daemon                                    | Removed                    | Only with `--workloads`      |
|  [03]   | Database, bucket, key-value store         | Stays. Unused servers stop | With `--delete`              |
|  [04]   | Public DNS name                           | Stays                      | Removed                      |
|  [05]   | Network, subnet, tunnel, reserved address | Stays                      | Removed                      |
|  [06]   | Managed server, disk, snapshot, image     | Stays                      | With `--delete`              |
|  [07]   | Machine at a provider                     | Stays, and costs money     | With `retireMachine`         |
|  [08]   | Object under `existing`                   | Forgotten, never touched   | Never touched                |
|  [09]   | Object under `adopt`                      | Stays                      | With `--delete`              |
|  [10]   | Object under `protect`                    | Stays                      | Stays until `protect` is off |

Objects that something else needs stay, and `destroy` names what needs it. `--delete` is final, as Zirbana makes no copy first.

To remove a provider machine, add `retireMachine(host, capacity, id, { storage: 'delete' })` to the environment in place of the machine and run `destroy`. It is refused while an app, container, daemon or the proxy is recorded on the machine, and with `delete` also while a recorded database volume is on it. Before the server goes, `destroy` waits until the TTL of the DNS records that led to it has passed. Without `storage`, the disks stay. DigitalOcean and Incus always delete the root disk, so they need `delete`.

`destroy --workloads` removes all containers, their networks, the daemons and the public DNS names of an environment, declared or not. Machines, managed servers and volumes stay, and the next `apply` starts everything again on the same data.

Keep a machine in the definition until nothing is left on it. If you took it out too early, `destroy` names what it holds, keeps service containers and provider machines, and exits with status 69. Declare the machine again to continue.

To close an environment for good, take out its apps, delete their data and retire its machines, in this order. Take `environment(...)` itself out last. No command can reach an environment that the definition does not name, and nothing reports what still runs there.

`destroy` refuses while a release is unfinished, so finish that with `apply` first. With `--workloads` it gives that release up. After an interruption, run the same `destroy` command again. It reports what is already gone and removes the rest.

## [08]-[NOT_BUILT]

- Traffic by weight, or between full sets. Inconclusive measurements keep the present share, as going on and going back both need evidence
- GitLab and Forgejo. Both take the definition from the production branch, as it runs with the credentials of the runner
- Rules for cost, region and retention. They judge objects that stay beside those that change, and a missing price never counts as free
