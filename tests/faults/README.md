# [FAULTS]

`zirbana-faults` injects one fault into a program under test: a request or reply that is lost or held up, a crash around an effect, or a cancellation. A sweep repeats the program with the fault at each of its calls, and a rival can act at that moment. The calls go through a wrapper around a function, an AWS SDK client, or a proxy for HTTP and PostgreSQL.

This case crashes a backup after each request to its store, then looks at what the next run finds:

```rust
use zirbana_faults::{Fault, SweepError, sweep};

#[tokio::test]
async fn a_backup_killed_after_any_request_is_finished_by_the_next() -> Result<(), SweepError<StoreError>> {
    sweep(Fault::CrashAfter, 4, async |point| {
        let store = Memory::default();
        drop(point.run(back_up(&store.behind(point))).await);
        back_up(&store).await?;
        assert_eq!(store.list().await?, ["orders"], "{point}");
        Ok(())
    })
    .await
}
```

`Memory::behind` keeps the failpoint and sends each operation through it:

```rust
async fn write(&self, key: &str, bytes: Bytes) -> Result<(), StoreError> { self.point.call(self.objects.write(key, bytes), || StoreError::Unanswered).await }
```

## [01]-[FAULTS]

`Fault::at(n)` returns a `Failpoint` whose calls count from zero, with the fault at call `n`. `Failpoint::off()` has none and counts alone. `run` returns the output of a program, or nothing once the fault ended it.

| [INDEX] | [FAULT]          | [EFFECT] | [CALLER]                     | [OTHER_CALLS]                                   |
| :-----: | :--------------- | :------- | :--------------------------- | :---------------------------------------------- |
|  [01]   | `LostRequest`    | None     | Receives the error of a loss | Go on                                           |
|  [02]   | `LostReply`      | Complete | Receives the error of a loss | Go on                                           |
|  [03]   | `DelayedRequest` | Later    | Waits until its case goes on | Go on                                           |
|  [04]   | `DelayedReply`   | Complete | Waits until its case goes on | Go on                                           |
|  [05]   | `Unreachable`    | None     | Receives the error of a loss | Earlier ones go on, later ones are lost too     |
|  [06]   | `CrashBefore`    | None     | Ends                         | Those under way finish, later ones never happen |
|  [07]   | `CrashAfter`     | Complete | Ends                         | Those under way finish, later ones never happen |
|  [08]   | `Cancellation`   | Complete | Ends                         | Go on, also in programs that start later        |

- `run` drops the program at a crash or cancellation
- At a crash the proxies close PostgreSQL connections and upgraded HTTP streams. Other HTTP requests they hold back stay open without an answer
- `interrupt` ends a program in another process with the function it takes. A cancelled call gets its reply after that
- `call` takes an error of the effect as an answer, which a `LostReply` hides
- Faults also happen to a request that never reached its server, as its caller cannot tell the difference
- `sweep` begins with a trial without a fault, whose calls it then faults in turn. So a program that fails by itself is reported as `no fault`
- It runs up to `width` trials at once. It fails when no trial reached its fault, or fewer than half of them did
- `SweepError` names the fault and call before the failure of the trial. `?` passes it on, whatever error the trial has

## [02]-[RIVALS]

`preempt` runs a program until it meets the fault, then a rival whole, then the program to its end, unless the fault ended it:

```rust
sweep(Fault::DelayedRequest, 4, async |point| {
    let store = Memory::default();
    let (saved, removed) = point.preempt(back_up(&store.behind(point)), store.remove("orders")).await;
    removed?;
    assert!(saved.is_some_and(|saved| saved.is_ok()), "{point}");
    Ok(())
})
.await
```

- In the trial without a fault, the rival follows the program. State the law so that this order meets it too
- Under `DelayedRequest`, the rival acts before each request in turn
- State a limit of its own for a program that waits for its rival, as the trial without a fault never ends otherwise

`interleave` finds what takes another switch, as when a rival reads what a program has half done and acts on it after that program ended. It runs the first program until one of its calls, the second until one of its own, then each to its end, for every pair of calls:

```rust
interleave(async |point| {
    let store = Memory::default();
    let (saved, pruned) = point.run(back_up(&store.behind(&point.first)), prune(&store.behind(&point.second))).await;
    ..
})
.await
```

Swap the programs to begin with the other one. Trials grow with the product of both numbers of calls, so take programs with some tens of calls. Let each case begin with a store that is in use, as a first use can sleep before it goes on and the programs then run one after the other.

### [02.1]-[PAUSES]

`Pause` stops one call of a program that the case drives itself:

```rust
let pause = Pause::before(0);
let writer = store.behind(&pause.point);
let mut writing = pin!(back_up(&writer));
let paused = pause.during(&mut writing).await?;
store.remove("orders").await?;
paused.resume();
writing.await?;
```

- `during` runs the program until the call arrives. A program that ends first is an error with its output
- Only the call that arrived can be resumed, and once. A dropped `Paused` leaves it waiting, for cases in which the answer never comes

## [03]-[SCHEDULES]

| [INDEX] | [NAME]                        | [WHAT_IT_DOES]                                                              |
| :-----: | :---------------------------- | :-------------------------------------------------------------------------- |
|  [01]   | `Schedule`                    | Generated argument of a property test. `run` polls programs in its order    |
|  [02]   | `cancel_after(polls, work)`   | Polls work once and up to `polls` times more, then drops it                 |
|  [03]   | `block_on`, `block_on_paused` | Run the work of a property test, by the clock of the system or a paused one |

Each poll of a `Schedule` is followed by a turn of the runtime, as requests inside `buffered` go on only after one. Time stands meanwhile. A program that sleeps goes on after the last draw, beside all others.

## [04]-[PROCESSES]

`child_process` gives a case the command of a second process that runs a program of the same case, to be started, killed or replaced from outside:

```rust
let serving = async {
    drop(endpoint.claim()?.serve(io::stderr(), &broker, IDLE, pending()).await?);
    Ok::<_, LeaseError>(())
};
let mut server = child_process(serving).await?.current_dir(&folder).spawn()?;
server.kill().await?;
```

- Call it before the case creates anything, as the second process runs the case from its beginning
- It ends with the program, with the status that `main` would have for that result. An error and a panic are told on its standard error
- Nothing reads its standard output, as the test harness prints there first
- Dropping its `Child` kills it

## [05]-[WIRE]

| [INDEX] | [FUNCTION]            | [CALLS_IT_COUNTS]                                                              |
| :-----: | :-------------------- | :----------------------------------------------------------------------------- |
|  [01]   | `wire::sdk`           | Requests of an AWS SDK client, apart from `GET` and `HEAD`                     |
|  [02]   | `wire::http`          | HTTP requests over a Unix socket that its predicate selects                    |
|  [03]   | `wire::http_over_tcp` | As `wire::http`, over TCP and at an address it returns                         |
|  [04]   | `wire::postgres`      | Answers of a PostgreSQL server that end with `ReadyForQuery`, sign-in included |
|  [05]   | `wire::relay`         | None. It passes the bytes of a Unix socket on                                  |
|  [06]   | `wire::served`        | None. It serves an `axum` router at an address it returns                      |
|  [07]   | `wire::serve`         | None. It hands each connection of a listener to its function                   |

- HTTP effects count as complete once the server has sent the head of its response
- PostgreSQL has executed a statement when its answer is counted, so a fault or pause before a call acts there like the one after it
- To stop a statement before it runs, take a lock it needs in a session of the case
- `wire::postgres` reads connections without TLS alone
- `Failpoint::silence` leaves the connections that run through `wire::postgres` open without another byte, as a dropped route does. New ones work
- Drop the handle of a proxy to end it
