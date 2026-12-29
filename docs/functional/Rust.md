# [FUNCTIONAL_RUST]

Shape a function as a calculation from values to a value. Give each wait and effect one operation that takes its decisions from such functions. [Functional programming](../quality/Functional.md) has the rules all languages share. Use [Rust](../rust/Rust.md) for what the language and runtime do, and [architecture](../architecture/Rust.md) for crates, modules and visibility.

## [01]-[STATES]

Decide what a subject is where its observation completes. Build one enum there, whose cases hold what their readers need. Later questions become methods of that enum.

```rust
struct Receipt(String);

struct Server {
    id: String,
    gigabytes: u32,
}

enum Order {
    Unsent,
    Sent(Receipt),
    Filled(Server),
}

enum Action {
    Create,
    Await(Receipt),
    Resize { id: String, gigabytes: u32 },
    Keep,
}

impl Order {
    fn new(receipt: Option<Receipt>, server: Option<Server>) -> Self { server.map(Self::Filled).or(receipt.map(Self::Sent)).unwrap_or(Self::Unsent) }

    fn action(self, gigabytes: u32) -> Action {
        match self {
            Self::Unsent => Action::Create,
            Self::Sent(receipt) => Action::Await(receipt),
            Self::Filled(server) if server.gigabytes < gigabytes => Action::Resize { id: server.id, gigabytes },
            Self::Filled(_) => Action::Keep,
        }
    }
}
```

Receipts can outlive their orders, so a server decides over a receipt. `new` states that precedence once. With `is_sent: bool` and `Option<Server>` passed on instead, each reader combines them again and can combine them differently.

Cases can say what happened (`Sent`). What a case holds, a closure takes or a lookup returns is a thing with a type, and that type gives the name: `Sent(receipt)`, `|lease| lease.expires`, `(server, record)`. When no noun fits, the value has no type of its own yet, as with a `Value`, a `bool` or an unnamed tuple. Decide what it is before you bind it.

- Put values that are present together in one case, or in one record behind a single `Option`
- Let each arm return the finished record. Flags that patch the result after the `match` ask its question again
- Replace a `bool` parameter with what the callee selects by it (range, policy, closure). Split a function whose flag selects unrelated bodies
- Give a record that changes in one field between stages a type parameter for that field, as `Change<Address, Work>` has for its work

## [02]-[STORED_VALUES]

Give a type to every value that one of our functions writes and another reads, also when a plan, a state file or a label lies between them. JSON is the form of the storage alone.

```rust
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
enum Work {
    Detachment { machine: String, stops_machine: bool },
    Runtime { engine: Option<String> },
    Database { name: String, replicas: u32 },
}

enum Interruption {
    None,
    Connections,
    Service,
}

impl Work {
    fn interruption(&self, former: Option<&Self>) -> Interruption {
        match (self, former) {
            (Self::Detachment { stops_machine: true, .. }, _) => Interruption::Service,
            (Self::Runtime { engine: Some(engine) }, Some(Self::Runtime { engine: Some(current) })) if engine != current => Interruption::Service,
            (Self::Database { .. }, Some(_)) => Interruption::Connections,
            (Self::Detachment { .. } | Self::Runtime { .. } | Self::Database { .. }, _) => Interruption::None,
        }
    }
}
```

With `work.get("stopsMachine")` in place of the case, a renamed field, another spelling and work of another kind all answer `None`, and the plan promises an apply without interruption. The typed record fails to decode and names the field. `deny_unknown_fields` reports a renamed `Option` as well.

- Build the case where the plan decides the work. Step, report and comparison then match it, in place of an address and the keys it implies
- Encode where a record is written. Decode where state is loaded, so that an unreadable record fails there, with its address
- Compare typed values. A report that lists the changed fields encodes both sides in one function
- Make what the plan cannot know yet an `Option`, as `engine` is. A field that can also be absent takes an enum (`Unknown`, `Absent`, `Value`)
- Let each module declare the type of its own work, and the module that joins them wrap these in one enum. None of them then imports from above
- Take the work of callers as a type parameter in a library that stores it, and let the caller define the enum
- Keep `Value` or `RawValue` for content that passes through and none of our code reads, such as the message of an app

## [03]-[SELECTION]

Look for the operation that already makes the choice: a join, a lookup that returns the entry, a calculation over what the option holds. Branch where cases do different things.

```rust
use std::collections::BTreeMap;

use itertools::{EitherOrBoth, Itertools};

struct Server {
    id: String,
    gigabytes: u32,
}

enum Action<'plan> {
    Create { gigabytes: u32 },
    Resize { server: &'plan Server, gigabytes: u32 },
    Remove(&'plan Server),
}

fn actions<'plan>(sizes: &'plan BTreeMap<String, u32>, servers: &'plan BTreeMap<String, Server>) -> impl Iterator<Item = (&'plan str, Action<'plan>)> {
    sizes.iter().merge_join_by(servers, |(name, _), (other, _)| name.cmp(other)).filter_map(|pair| match pair {
        EitherOrBoth::Left((name, &gigabytes)) => Some((name.as_str(), Action::Create { gigabytes })),
        EitherOrBoth::Both((name, &gigabytes), (_, server)) => (server.gigabytes != gigabytes).then_some((name, Action::Resize { server, gigabytes })),
        EitherOrBoth::Right((name, server)) => Some((name, Action::Remove(server))),
    })
}
```

Both maps are in key order, so one pass pairs them. `Right` is a server without a declaration, which a lookup for each declared name never finds.

- Pass an option on to the work that needs its value (`OptionFuture::from(login.map(connect))`). A flag taken from it loses the value
- Sort by the key before `chunk_by`, which joins neighbors alone, or collect per key with `into_grouping_map`

## [04]-[TRANSITIONS]

Loops belong to races and waits. Write each once, in the operation that owns the race or the wait, and take the decision from the caller as a pure function.

| [INDEX] | [LOOP]                                  | [FORM]                                                                             |
| :-----: | :-------------------------------------- | :--------------------------------------------------------------------------------- |
|  [01]   | Lost race on a versioned record         | `revise(derive)`, once per store                                                   |
|  [02]   | Wait for a provider or host             | `poll(observe)` under one deadline, once per library                               |
|  [03]   | Procedure that survives a restart       | Stage that says what follows, saved before its command                             |
|  [04]   | Replies, timers and signals of a worker | One `Input` enum, `step(input, now) -> (Vec<Command>, ControlFlow<Outcome, Wake>)` |
|  [05]   | Pages of a listing                      | `stream::try_unfold` from the cursor, `try_flatten` over its pages                 |

### [04.1]-[RACES_AND_WAITS]

```rust
trait Versioned {
    type State;
    type Version;
    type Error;

    async fn read(&self) -> Result<(Self::Version, Self::State), Self::Error>;

    async fn replace(&self, version: Self::Version, state: Self::State) -> Result<bool, Self::Error>;

    async fn revise<T>(&self, derive: impl Fn(Self::State) -> Result<(Self::State, T), Self::Error>) -> Result<T, Self::Error> {
        loop {
            let (version, state) = self.read().await?;
            let (next, result) = derive(state)?;
            if self.replace(version, next).await? {
                break Ok(result);
            }
        }
    }
}
```

`replace` returns `false` when another writer changed the version first. `derive` then runs again on the newer state, so it decides and starts nothing. Registering a claim, dropping one and moving the state elsewhere are derivations over one `revise`.

- Let `observe` answer settled, pending with a reason, or failed. Keep the last reason outside the future that the deadline drops, for the error
- Order the branches of a `biased` `select!` by what may not wait: a request to stop, replies, deadlines, new work
- Compute the end of a wait once, as an `Instant`, and bound attempts and pauses by it. `with_total_delay` of `backon` counts the pauses alone

### [04.2]-[RESTARTS]

Procedures with a point of no return decide per stage what a failure leads to. Write that once, as a function from the stage and the answer to its command.

```rust
use core::ops::ControlFlow;

enum Stage {
    Copying,
    Pausing,
    Switching,
    Undoing,
}

enum Answer {
    Done,
    Failed,
    Interrupted,
}

enum Outcome {
    Restored,
    Undone,
    Unfinished,
}

impl Stage {
    const fn next(&self, answer: &Answer) -> ControlFlow<Outcome, Self> {
        match (self, answer) {
            (Self::Copying, Answer::Done) => ControlFlow::Continue(Self::Pausing),
            (Self::Pausing, Answer::Done) => ControlFlow::Continue(Self::Switching),
            (Self::Switching, Answer::Done) => ControlFlow::Break(Outcome::Restored),
            (Self::Undoing, Answer::Done) => ControlFlow::Break(Outcome::Undone),
            (Self::Copying | Self::Pausing, Answer::Failed) => ControlFlow::Continue(Self::Undoing),
            (Self::Switching | Self::Undoing, Answer::Failed) | (_, Answer::Interrupted) => ControlFlow::Break(Outcome::Unfinished),
        }
    }
}
```

Drivers save a stage, perform its one command and ask `next`. Failures before `Switching` undo the copy. Failures from `Switching` on, and interruptions anywhere, end the run. The next one goes on from the saved stage, so no step asks whether it was resumed.

- Let each command look before it acts, as it may have taken effect before the restart
- Store in the case what the next process needs. Connections, clocks and sleeps stay in the driver

## [05]-[CONCURRENCY]

Decide how much runs at once, what one failure means for the rest and who finishes the work of a cancelled caller.

### [05.1]-[LIMITS]

```rust
use core::num::NonZero;

use futures::stream::{self, StreamExt};
use itertools::{Either, Itertools};

async fn settle_all<K, T, E>(work: impl IntoIterator<Item = (K, impl Future<Output = Result<T, E>>)>, limit: NonZero<usize>) -> (Vec<(K, T)>, Vec<(K, E)>) {
    let requests = work.into_iter().map(async |(key, request)| (key, request.await));
    let outcomes = stream::iter(requests).buffer_unordered(limit.get()).collect::<Vec<_>>().await;
    outcomes.into_iter().partition_map(|(key, outcome)| match outcome {
        Ok(value) => Either::Left((key, value)),
        Err(error) => Either::Right((key, error)),
    })
}
```

`collect` waits for every request, so each one that reached a supplier has its outcome beside its key. `try_collect` returns at the first error and drops the requests under way. Clippy refuses `try_join_all` for that reason and does not see this form.

| [INDEX] | [WORK]                                   | [FORM]                                                                |
| :-----: | :--------------------------------------- | :-------------------------------------------------------------------- |
|  [01]   | Effects under a limit                    | `buffer_unordered` and `collect`, then `partition_map` or `Validated` |
|  [02]   | Few effects, fixed in number             | `join!` or `join_all`, then the same partition                        |
|  [03]   | Reads that are useless once one fails    | `buffer_unordered` and `try_collect`                                  |
|  [04]   | Results needed in the order of the input | `buffered`, where a slow first item keeps the slots of later ones     |
|  [05]   | Steps that need each other               | Graph under one scheduler, which withholds what a failure affects     |
|  [06]   | Separate operations on one connection    | `Semaphore` beside the connection                                     |

- Finish the work inside the buffered future. An `await` behind the buffer (`then`, body of a `while let`) stops all others until it returns
- Apply a limit at one level. Work that runs `limit` items, each with `limit` parts, reaches its square

### [05.2]-[CANCELLATION]

Timeouts and `select!` cancel a caller by dropping its future. After its current `await` only destructors run, and those cannot wait. Move work that needs a cleanup into a task of its own. Leave the caller a guard that tells the task when nobody waits any more.

```rust
use tokio::task::JoinError;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

struct Failure<E> {
    first: E,
    cleanup: Option<E>,
}

fn combine<T, E>(outcome: Result<T, E>, cleanup: Result<(), E>) -> Result<T, Failure<E>> {
    match (outcome, cleanup) {
        (Ok(value), Ok(())) => Ok(value),
        (Ok(_), Err(first)) => Err(Failure { first, cleanup: None }),
        (Err(first), cleanup) => Err(Failure { first, cleanup: cleanup.err() }),
    }
}

async fn with_cleanup<T, E, Work, Cleanup>(tasks: &TaskTracker, work: impl FnOnce(CancellationToken) -> Work, cleanup: Cleanup) -> Result<T, Failure<E>>
where
    T: Send + 'static,
    E: From<JoinError> + Send + 'static,
    Work: Future<Output = Result<T, E>> + Send + 'static,
    Cleanup: Future<Output = Result<(), E>> + Send + 'static,
{
    let cancellation = CancellationToken::new();
    let _caller = cancellation.clone().drop_guard();
    let work = work(cancellation);
    let task = tasks.spawn(async move { combine(work.await, cleanup.await) });
    task.await.unwrap_or_else(|error| Err(Failure { first: error.into(), cleanup: None }))
}
```

`_caller` is dropped with the caller's future and cancels the token. `work` ends where it can, `cleanup` runs, and `combine` keeps its error beside the first one.

- Race waits against the token inside `work`, and let a request that was sent get its answer
- Pass the outcome of `work` to the cleanup when success commits and failure rolls back
- Wait for the tracker before the runtime ends, within a limit. `wait` returns only after `close`, and a closed tracker still accepts tasks
- Spawn the release of a dropped handle on the same tracker, through a `Handle` saved at construction. `Drop` can run on a thread without a runtime
- Give a drain and an abort a token each. The second request, or the deadline of the first, cancels the abort
- Panics and killed processes skip the cleanup. Save before the work begins what the next run would then have to finish

## [06]-[FAILURE]

Stop a calculation at its first error. Gather the errors of effects, as each one that ran may have changed something.

- Keep `?` and `collect::<Result<_, _>>()` to calculations. After effects they report one failure and lose the other outcomes
- Flattening a sequence of results drops errors because `Err` contributes zero items
- State one precondition with `check.ok_or(error)?`, or `ok_or_else` when the error costs work. Name the check for what must hold
- Give a value a type its constructor proves when callers repeat a row of checks over it
- Give a refusal a case with fields and write its sentence in `Display`. A closure from `&str` to an error leaves callers a text to compare
- Answer what callers ask of an error (`is_transient`, `refusal`) in a method of its type, which matches the cases once

## [07]-[SMELLS]

Follow each form to the decision behind it and rebuild there. Rewriting the expression in place keeps the decision where it was.

| [INDEX] | [SMELL]                                                       | [REBUILD]                                                       |
| :-----: | :------------------------------------------------------------ | :-------------------------------------------------------------- |
|  [01]   | `OptionFuture::from(flag.then(\|\| work()))`                  | `work` over the collection or option that decided the flag      |
|  [02]   | `(!items.is_empty()).then(..)` with `unwrap_or_default()`     | Operation that returns empty for empty                          |
|  [03]   | Run of `let is_…` and `let has_…` before a `match`            | Enum of the states, matched once                                |
|  [04]   | `_ => false`, `_ => None` or `_ => {}` over an owned enum     | Every case named, as a wildcard also answers for future ones    |
|  [05]   | `provider == Provider::X` in shared code                      | Capability or limit from the implementation                     |
|  [06]   | `rows.iter().find(\|row\| row.id == id)` per item             | Map built once, its entry passed on                             |
|  [07]   | Loop over declarations, then one over what they left          | `merge_join_by` over both maps                                  |
|  [08]   | Method per question on one wide context, each searching again | Record of a subject's facts, built once and read by field       |
|  [09]   | Same slice pattern over an address in sibling functions       | One conversion into an enum                                     |
|  [10]   | `work.get("…")` or `json!` over what our own code wrote       | Typed case, decoded where state is loaded                       |
|  [11]   | Field, status or kind compared as text                        | Enum decoded where the text arrives                             |
|  [12]   | `if !resumed` around the steps of a procedure                 | Stage that the run starts from                                  |
|  [13]   | `loop` with a `sleep` and a local for the last error          | `poll` under one deadline                                       |
|  [14]   | `work.await?` followed by `release.await?`                    | Task that runs both and keeps both errors                       |
|  [15]   | `Some(value) => Some(read(value)?), None => None`             | `value.map(read).transpose()?`                                  |
|  [16]   | `let (a, b, c) = (x, y, z)` over unrelated values             | Pattern on their owner, or one binding each                     |
|  [17]   | `clone()` to compare, look up or pass on                      | Borrowed key, destructured owner, or `Arc` for shared ownership |
|  [18]   | Struct that carries one call's arguments                      | Parameters, or a method on the value that owns most of them     |
|  [19]   | Function whose body is one call with the same arguments       | That call                                                       |
