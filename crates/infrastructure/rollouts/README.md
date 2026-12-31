# [ROLLOUTS]

`zirbana-rollouts` decides how many copies of a program run and where, and how a new version takes over from the one that runs. It says which copies start, return and leave, which part of the visitors each version gets, when a step passes and what happens when the new version does worse. It contacts nothing. Your program reads what runs, carries out the answer and asks again.

## [01]-[ONE_RELEASE]

```toml
[dependencies]
jiff = "1"
zirbana-rollouts = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

This function takes a program through a release. The caller reads the copies, publishes the weights to a proxy, starts and stops copies, compares both versions and stores the stage. It needs the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml).

```rust
use std::error::Error;
use std::thread::sleep;
use std::time::Duration;

use jiff::Timestamp;
use zirbana_rollouts::copies::{Action, Versions, Weight, Workload};
use zirbana_rollouts::rollout::{Next, Rollback, Rollout, Strategy, Until, Verdict};

pub fn release(
    strategy: &Strategy,
    read: impl Fn() -> Vec<Workload<String, String>>,
    publish: impl Fn(&Workload<String, String>, Versions<Option<Weight>>),
    perform: impl Fn(Vec<Action<'_, String, String>>),
    compare: impl Fn(Timestamp) -> Verdict,
    store: impl Fn(&Rollout),
) -> Result<(), Box<dyn Error>> {
    let Some(mut rollout) = Rollout::begin(strategy, Rollback::Possible, &read()) else { return Ok(()) };
    loop {
        store(&rollout);
        for workload in read() {
            publish(&workload, workload.weights(rollout.split()));
            perform(workload.actions(rollout.split()));
        }
        let (fleet, now) = (read(), Timestamp::now());
        let verdict = rollout.since().map(&compare);
        rollout = match rollout.next(strategy, &fleet, None, verdict, now) {
            Next::Stage(stage) => stage,
            Next::Wait { stage, until: Until::Person } => return Err(stage.to_string().into()),
            Next::Wait { stage, until: Until::Time(left) } => {
                sleep(left.min(Duration::from_mins(1)));
                stage
            }
            Next::Wait { stage, until: Until::Change } => {
                sleep(Duration::from_secs(5));
                stage
            }
            Next::Complete => return Ok(()),
            Next::Undone(cause) => return Err(cause.to_string().into()),
        };
    }
}
```

With steps of 10 and 50 percent, a program of ten copies runs 1, 5 and 10 new ones beside the ten former ones. After `Next::Complete` the new version is the current one. Pass it as `stable` from then on, with `Split::Stable`, and every other copy as `candidate`. The former copies then leave in the rounds that follow, without a stage of their own. `Verdict` comes from [`Limits::compare`](../../observability/monitoring/README.md#04-comparisons) over samples of both versions.

## [02]-[COPIES]

`Workload` holds the copies of one program: how many are desired, how many more may run meanwhile, and what each place has. `Split` says which versions should run. `Workload::actions` answers from the copies that serve at that moment, so a changed count, a full place or an interrupted round needs no plan of its own. Take rounds in this order until no action is left:
1. Publish `Workload::weights` to the copies that serve
2. Carry out the actions together, and wait until started and resumed copies are ready
3. Record what every copy does now, and read it again

| [INDEX] | [ACTION] | [MEANING]                                                                                     |
| :-----: | :------- | :-------------------------------------------------------------------------------------------- |
|  [01]   | `Resume` | Draining or stopped copy serves again                                                         |
|  [02]   | `Start`  | One new copy at a place                                                                       |
|  [03]   | `Drain`  | Others serve. The copy takes nothing new, and ends when its connections or jobs do            |
|  [04]   | `Stop`   | Another copy needs the place of a draining one. End it within its stop budget and wait for it |

Each place has a slot for every copy it takes, and offers them to a version in this order:

| [INDEX] | [SLOT]                                | [ACTION]                                |
| :-----: | :------------------------------------ | :-------------------------------------- |
|  [01]   | Has a copy of the version that serves | None, as the copy stays                 |
|  [02]   | Has a copy of the version that drains | `Resume`                                |
|  [03]   | Is free                               | `Start`, or `Resume` for a stopped copy |
|  [04]   | Has another copy that drains          | `Stop`, then the row above              |
|  [05]   | Has another copy that serves          | `Drain`, then the rows above            |

Each version takes the best offer of all places until it has its copies. The earliest row is best, then the slot for which the fewest copies have to go, superseded and idle ones first, then the place where the version has the fewest copies for the `desired` part. During a step the new version chooses first and otherwise the current one. The other version then gets what the split leaves to it. Copies without a slot leave.

- Copies whose slot another one takes leave first, then superseded ones, then those beyond what their place takes
- Idle copies leave after those, first from the place with the most beyond its part
- Of equal copies at a place, the first you name leaves first. The last one to leave is the first to be resumed
- Copies leave once enough others serve. Where no slot opens otherwise, a single copy leaves before the next one starts
- Missing room is no reason to leave. Copies without another place stay and serve, also when the only machine is drained
- While the places hold fewer copies than desired, a step ends none of them for a new one. A return goes on
- Steps below the whole leave the former version room for the copies it still needs, and for one at least
- Where one place alone has room for either version, it keeps the former one until the step that has the whole
- Each version gets its part of the visitors, within what its copies can carry. A version without a serving copy gets none
- Programs of one release move toward the same split, each as fast as its places allow

What to pass:
- `room` counts the copies a place takes beyond its `desired` ones, whatever runs there now. `None` is no limit
- Copies that exclude each other, as with a fixed port or a GPU, have `room: Some(0)`, also while none of them runs
- `is_exclusive` is for a place where one version runs at a time, as with a volume that one version may mount
- At an exclusive place, all former copies stop before the first new one starts
- Former copies at exclusive places with `desired: 0` need no slot to serve on, so the new version takes the place the process moves to
- Drained places have `desired: 0` and `room: Some(0)`. Leave out a place that is lost
- Treat a place that does not answer as drained, and its copies as `Draining`. They count as none and get no visitors until it answers
- Copies that run and are not ready yet are `Draining`, so that they are resumed before another one starts
- Copies that are ready at a place visitors cannot reach yet are `Ready`. They count as serving and get no part of the visitors
- While some are `Ready`, copies that visitors reach leave only as far as the others they reach suffice. A return goes on
- At a place that runs all copies of a version under one name, such as a cluster, repeat that ID once per copy
- Count the actions per ID at such a place. `Start` asks for one more there too
- `only` names the version that has the program, when the other one lacks it. In a first release, that is the candidate for every program
- Programs that both versions run unchanged have `only: Some(Version::Stable)`, and no step touches them
- Take the use of all other programs and of older versions off `room`

Copies can need a successor although their version stays, such as after a moved volume or address. Pass them as `Standing::Outdated`, and the next rounds replace them within the `surge`. Where no place has room for one more, or the copies exclude each other, they serve on. To replace a copy all the same, pass it as `Standing::Superseded`.

With an open release, its copies are the `candidate`, and everything else that serves is `stable`. A newer release can begin at any moment, whatever the stage of the open one. Drop that stage, pass its copies among the stable ones as `Superseded`, and call `Rollout::begin`. They serve until enough others do, and are never started or resumed again.

Between releases, the current version is `stable`, everything else is the `candidate`, and the split is `Split::Stable`. A count that changes at any time, as with [autoscaling](#06-autoscaling), goes into `desired`.

## [03]-[STEPS]

`Strategy` holds the growing `steps`, the `surge` as a part of the desired copies, and `bake`.

- By default every former copy stays until the last step has passed, so a return starts nothing
- `Strategy::surge` gives the number for `Workload::surge`
- Steps that change neither copies nor visitors are skipped. A first release goes to the whole at once, without an analysis
- `Bake` has the time a step serves at least, and `within` for the time its limits may take. A verdict within the limits ends the step between both
- Copies that are missing during a step start again, and then its time begins anew
- Former copies that a step keeps start elsewhere when the new version takes their place
- While an environment is stopped, or lost a place and has no room for its copies, it passes no step
- `Strategy::undecidable` names the steps whose limits need more time than `within`, from a sample of each running program that serves requests
- That calculation takes the part a step really sends, such as 50 percent when one copy of a pair changes
- `Workload::outlook` answers how many copies of each version run once nothing is left to do, with their parts
- `Workload::is_reached` says whether nothing is left to do
- `Split::share` is the least part of its visitors that the new version gets in any program
- `Strategy::weights` lists the steps a release of these programs takes. With the outlook of each, a plan can show both before anything starts
- At 5 percent of the traffic, a verdict can take over ten times as long as at the whole

| [INDEX] | [VERDICT]     | [WHAT_FOLLOWS]                                                                               |
| :-----: | :------------ | :------------------------------------------------------------------------------------------- |
|  [01]   | Within        | Next step, once the least time has passed                                                    |
|  [02]   | Exceeded      | Return of the former version at once. Where it cannot serve, the step waits for a person     |
|  [03]   | Undecided     | Another look with the next reading. After `within`, the step waits for a person              |
|  [04]   | No time helps | Step waits for a person after the least time, as the measurements are too coarse for a limit |

`Next::Wait` keeps the stage, and its `until` says what ends the wait:

| [INDEX] | [UNTIL]  | [WHAT_ENDS_THE_WAIT]                                                                                   |
| :-----: | :------- | :----------------------------------------------------------------------------------------------------- |
|  [01]   | `Change` | Round that completes the copies, more room, the end of the `Hold`, or a verdict where you passed none  |
|  [02]   | `Time`   | Time that is left at least. Look earlier as well, as a new version that does worse returns at any look |
|  [03]   | `Person` | `Rollout::promote`, which passes the step at the next look                                             |

`Rollout::promote` also passes a step below the whole that still waits for a former copy to start. `Rollout::since` answers while a step is compared, and `Rollout::pause` says why it waits for a person.

Pass a `Hold` for what the counts do not show. `Starting` lets a comparison go on while copies become ready, and with `Obstructed`, as for a machine that does not answer, it begins again once they are back. A step passes under neither, and a new version that does worse returns all the same.

## [04]-[RETURNS]

`Rollout::undo` takes a new version back after a failure or on request. Visitors return in the first round, before a copy starts or ends, as far as the former copies can carry them. The return is done when no copy of the new version serves. A copy without another place keeps it waiting until there is room, or until a newer release takes over.

- `Rollback::Blocked` says that the former version cannot serve any more, such as after a change of the database, with what prevents it
- While a return is blocked, `undo` answers `None`, and the step stays as it is
- `Rollout::rollback` says for a stage that goes forward whether the former version can return
- Ask it before you replace an open release by a newer one
- Whether it can return changes while a step lasts. `Rollout::with_rollback` gives the stage the present answer before the next `next` or `undo`
- Stages that already return answer `undo` with themselves, and `promote` with `None`, as the shift to the whole does
- After the last step there is no stage to undo. Release the former version again as a new one

`Rollout` implements `Serialize` and `Deserialize`. Store it before each round and go on from it after a restart. Counts are not part of it, as each round reads them.

## [05]-[RECORDED_PROCEDURES]

With the feature `provisioning`, a rollout runs as a step of [`zirbana-provisioning`](../provisioning/README.md). Record the stage beside what else your procedure keeps, and answer `Until::Change` with a wait for what holds the copies. `Rollout::undo_step` is the function that `Step::proceed` and `Record::withdraw` ask. A change that a newer one supersedes ends without an undo, as the newer release takes over from all copies.

## [06]-[AUTOSCALING]

`Autoscaler` answers how many copies the use of a program needs. The count goes into `Workload::desired`, and a release changes the versions within it. This function follows the age of the oldest job, from no worker to eight:

```rust
#![feature(default_field_values)]

use std::error::Error;
use std::num::NonZero;
use std::thread::sleep;
use std::time::Duration;

use jiff::Timestamp;
use nonempty_collections::nev;
use zirbana_rollouts::autoscaling::{Autoscaler, Backlog, Cause, Desired, Load, Policy, Target};

pub fn follow(mut read: impl FnMut() -> (usize, Backlog), mut start_or_stop: impl FnMut(usize)) -> Result<(), Box<dyn Error>> {
    let most = NonZero::new(8).ok_or("at least one copy")?;
    let policy = Policy::new(0, most, nev![Target::QueueAge(Duration::from_secs(30))], None)?;
    let since = Timestamp::now();
    let mut scaler = Autoscaler::new(Desired { copies: 0, since, cause: Cause::Declared }, since);
    loop {
        let (serving, backlog) = read();
        scaler = scaler.advance(&policy, &Load { serving, queues: Some(vec![backlog]), .. }, Timestamp::now());
        start_or_stop(scaler.desired().copies);
        sleep(Duration::from_secs(1));
    }
}
```

| [INDEX] | [TARGET]        | [COPIES]                                                                                              |
| :-----: | :-------------- | :---------------------------------------------------------------------------------------------------- |
|  [01]   | `Cpu`, `Memory` | Use of all copies divided by the target, 0.9 at most. Copies at their limit double, as more is unseen |
|  [02]   | `Requests`      | Requests per second divided by the target                                                             |
|  [03]   | `QueueAge`      | Enough to start each ready job within the age from now, and those that arrive meanwhile               |

- Where a program has more than one target, the largest count decides
- More copies are asked for at once. Fewer are asked for once no reading of the stabilization needed more, five minutes by default
- What was read is a need. Only a reading of every target lets the count fall
- Readings that miss copies or an entrance are a need of what they have, and begin no new stabilization
- While no copy serves, requests and use say nothing, but an empty queue does
- Counts of 0 rise for a waiting job alone, whatever the last copy still uses on its way out
- Use within a tenth of the target changes nothing
- Copies of both versions side by side share requests and CPU, but each has memory of its own. That second memory is no need
- Queues never get more copies than their jobs have need of slots, counting those that arrive within the age

Keep one `Autoscaler` per program and call `advance` at each reading, with the policy as it is declared then. Another range or target takes part at once, and what former readings needed still holds. Store `Desired` when it changes and pass it to `new` after a restart. The scaler then waits a whole stabilization before it stops a copy, as it has lost its former readings. `Desired::cause` is the target behind the count, also when a former reading still holds it.

`None` in a `Load` is a measure nobody read, so that reading stops no copy.

- `serving` counts the copies that take work, of all versions together
- Leave copies that still start out of `serving` and out of the readings, as their start uses more than their work
- `cpu` and `memory` hold one reading per copy, as a part of its limit. A copy without one counts as idle for more copies and as busy for fewer
- `Requests::is_complete` is false when a proxy was not read. What the others counted can ask for more copies and never for fewer
- `Worker` says what a fully busy copy does: how many jobs it holds at once, and how long one attempt takes
- Without a `Worker`, one ready job wakes one copy, and copies double while the oldest job is too old
- `next_ready` wakes a copy for a delayed job that comes due within the age
