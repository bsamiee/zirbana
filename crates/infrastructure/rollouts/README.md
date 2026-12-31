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
use zirbana_rollouts::rollout::{Next, Rollback, Rollout, Strategy, Verdict};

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
        let verdict = rollout.analysis().map(|analysis| compare(analysis.since()));
        rollout = match rollout.next(verdict, strategy, &fleet, Duration::from_mins(1), now) {
            Next::Stage(stage) => stage,
            Next::Wait { stage, after: Some(after) } => {
                sleep(after);
                stage
            }
            Next::Wait { stage, after: None } => return Err(stage.to_string().into()),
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
|  [05]   | `Scale`  | New number of copies, at a place that counts them itself                                      |

- Copies leave when enough others serve, whether a step, a smaller count or a drained place asks for it
- Missing room is no reason to leave. Copies without another place stay and serve, also when the only machine is drained
- While places are missing and fewer copies serve than desired, a step takes none of them. A return goes on
- Without room for one more, a single copy leaves before the next one starts
- Superseded copies leave first, then those at a place that is too full. Busy ones leave last
- Of equal copies at a place, the first you name leaves first
- Each version gets its part of the visitors, within what its copies can carry. A version without a serving copy gets none
- Places for one copy keep the former version until the step that has the whole
- Programs of one release move toward the same split, each as fast as its places allow

What to pass:
- `room` counts the copies a place takes beyond its `desired` ones, whatever runs there now. `None` is no limit
- Copies that exclude each other, as with a fixed port or a GPU, have `room: Some(0)`, also while none of them runs
- `is_exclusive` is for a place where one version runs at a time, as with a volume that one version may mount
- At an exclusive place, all former copies stop before the first new one starts
- In the step that has the whole, former copies at exclusive places with `desired: 0` serve until the first new one starts
- Drained places have `desired: 0` and `room: Some(0)`. Leave out a place that is lost
- Treat a place that does not answer as drained, and its copies as `Draining`. They count as none and get no visitors until it answers
- Copies that run and are not ready yet are `Draining`, so that they are resumed before another one starts
- Copies that are ready at a place visitors cannot reach yet are `Ready`. They count as serving and get no part of the visitors
- While some are `Ready`, copies that visitors reach leave only as far as the others they reach suffice. A return goes on
- `Members::Count` is for a place that chooses its copies itself, such as a cluster. Lower its number after the weights for it are published
- `only` names the version that has the program, when the other one lacks it. In a first release, that is the candidate for every program
- Programs that both versions run unchanged have `only: Some(Version::Stable)`, and no step touches them
- Take the use of all other programs and of older versions off `room`

Copies can need a successor although their version stays, such as after a moved volume or address. `Workload::renewed` marks those you name, so that the next rounds replace them within the `surge`. Where no place has room for one more, or the copies exclude each other, they serve on. To replace a copy all the same, pass it with `is_superseded`.

With an open release, its copies are the `candidate`, and everything else that serves is `stable`. A newer release can begin at any moment, whatever the stage of the open one. Drop that stage, pass its copies among the stable ones with `is_superseded`, and call `Rollout::begin`. They serve until enough others do, and are never started or resumed again. At a place that counts its copies, give a superseded version a place of its own, drained.

Between releases, the current version is `stable`, everything else is the `candidate`, and the split is `Split::Stable`. A count that changes at any time, as with [autoscaling](#06-autoscaling), goes into `desired`.

## [03]-[STEPS]

`Strategy` holds the growing `steps`, the `surge` as a part of the desired copies, and `bake`.

- By default every former copy stays until the last step has passed, so a return starts nothing
- `Strategy::surge` gives the number for `Workload::surge`
- Steps that change neither copies nor visitors are skipped. A first release goes to the whole at once, without an analysis
- `Bake` has the time a step serves at least, and `within` for the time its limits may take. A verdict within the limits ends the step between both
- Copies that are missing during a step start again, and then its time begins anew
- While an environment is stopped, or lost a place and has no room for its copies, it passes no step
- `Strategy::undecidable` names the steps whose limits need more time than `within`, from a sample of each running program that serves requests
- That calculation takes the part a step really sends, such as 50 percent when one copy of a pair changes
- `Workload::outlook` plays the rounds until nothing is left to do, and answers how many copies of each version run then, with their parts
- `Strategy::weights` lists the steps a release of these programs takes. With the outlook of each, a plan can show both before anything starts
- At 5 percent of the traffic, a verdict can take over ten times as long as at the whole

| [INDEX] | [VERDICT]     | [WHAT_FOLLOWS]                                                                               |
| :-----: | :------------ | :------------------------------------------------------------------------------------------- |
|  [01]   | Within        | Next step, once the least time has passed                                                    |
|  [02]   | Exceeded      | Return of the former version at once. Where it cannot serve, the step waits for a person     |
|  [03]   | Undecided     | Another look with the next reading. After `within`, the step waits for a person              |
|  [04]   | No time helps | Step waits for a person after the least time, as the measurements are too coarse for a limit |

Pass `None` as the verdict while a step still moves its copies, or when nobody could compare the versions. A compared step is then looked at again.

`Next::Wait` without a time waits for a person. `Rollout::promote` passes that step at the next look, and also one below the whole that still waits for a former copy to start. While the places have too little room for the desired copies, a step waits with a time.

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

With the feature `provisioning`, a rollout runs as a step of [`zirbana-provisioning`](../provisioning/README.md). `Next` converts into the `Next` of a procedure, and `Rollout::undo_step` is the function that `Step::proceed` and `Record::withdraw` ask. A change that a newer one supersedes ends without an undo, as the newer release takes over from all copies. The feature `schema` adds JSON schemas for declared and stored types.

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
use zirbana_rollouts::autoscaling::{Autoscaler, Backlog, Load, Policy, Target};

pub fn follow(mut read: impl FnMut() -> (usize, Backlog), mut start_or_stop: impl FnMut(usize)) -> Result<(), Box<dyn Error>> {
    let most = NonZero::new(8).ok_or("at least one copy")?;
    let policy = Policy::new(0, most, nev![Target::QueueAge(Duration::from_secs(30))], None)?;
    let mut scaler = Autoscaler::new(&policy, None, 0, Timestamp::now());
    loop {
        let (serving, backlog) = read();
        scaler = scaler.advance(&Load { serving, queues: Some(vec![backlog]), .. }, Timestamp::now());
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

Keep one `Autoscaler` per program and call `advance` at each reading. Store `Desired` when it changes and pass it to `new` after a restart. The scaler then waits a whole stabilization before it stops a copy, as it has lost its former readings. `Desired::cause` is the target behind the count, also when a former reading still holds it.

`None` in a `Load` is a measure nobody read, so that reading stops no copy.

- `serving` counts the copies that take work, of all versions together
- Leave copies that still start out of `serving` and out of the readings, as their start uses more than their work
- `cpu` and `memory` hold one reading per copy, as a part of its limit. A copy without one counts as idle for more copies and as busy for fewer
- `Requests::is_complete` is false when a proxy was not read. What the others counted can ask for more copies and never for fewer
- `Worker` says what a fully busy copy does: how many jobs it holds at once and how many it finishes per second
- Without a `Worker`, one ready job wakes one copy, and copies double while the oldest job is too old
- `next_ready` wakes a copy for a delayed job that comes due within the age
