# [RUST]

Which rules the compiler can hold in place of a reader's memory, and what the runtime does with a future, a handle and a process. Use [functional Rust](../functional/Rust.md) for the shape of a calculation, and [architecture](../architecture/Rust.md) for crates, modules, visibility and public signatures.

## [01]-[TOOLCHAIN]

Our pinned nightly solves traits with the next solver and checks borrows with Polonius, without a flag for either. Name each unstable feature in the crate that uses it. Features the compiler calls incomplete also warn, and Cargo denies warnings here, so such a crate states `#![expect(incomplete_features, reason = "…")]` as well.

### [01.1]-[LANGUAGE]

Each form replaces code that a crate would otherwise write by hand. Mark the function that makes row 09 with `#[define_opaque(Saving)]`. Sections below name the features of what they explain. Row 01 needs a field with a default, as in `retries: u8 = 3`. The standard library, `serde`, `schemars` and `clap` derive for such a struct. Derives that still parse with `syn` 2 panic on it, among them those of `derive_more`, `thiserror`, `strum` and `sqlx`.

| [INDEX] | [FORM]                                             | [FEATURE]                  | [REPLACES]                                             |
| :-----: | :------------------------------------------------- | :------------------------- | :----------------------------------------------------- |
|  [01]   | `Order { call, .. }`                               | `default_field_values`     | `Default` that has to invent the required fields       |
|  [02]   | `At { source: deref!(Error::Foreign(cause)), .. }` | `deref_patterns`           | Second `match` behind a `Box` or `Arc`                 |
|  [03]   | `try { read(path)?.parse()? }`                     | `try_blocks`               | Closure called at once, which also catches `return`    |
|  [04]   | `try bikeshed Result<Port, Fault> { … }`           | `try_blocks_heterogeneous` | Same, where `?` has to convert the error               |
|  [05]   | `\|\| send(&move(name), id)`                       | `move_expr`, incomplete    | Clones in front of a closure that must own one value   |
|  [06]   | `for<'row> \|row: &'row Row\| -> &'row str { … }`  | `closure_lifetime_binder`  | Named function that ties a result to its argument      |
|  [07]   | `#[derive(Reborrow)] struct Streams<'run> { … }`   | `reborrow`                 | `&mut Streams<'_>`, as a struct of `&mut` fields moves |
|  [08]   | `type Files = impl Stream<Item = File> + Send;`    | `impl_trait_in_assoc_type` | Boxed stream in the implementation of a service        |
|  [09]   | `type Saving = impl Future<Output = Receipt>;`     | `type_alias_impl_trait`    | Boxed future in a field                                |
|  [10]   | `type Scope: Display = String;`                    | `associated_type_defaults` | Same line in nearly every implementation               |
|  [11]   | `trait Native = Resource + Serialize where …;`     | `trait_alias`              | Bounds repeated at every function                      |
|  [12]   | `pub reuse Store::read { &self.inner }`            | `fn_delegation`            | Method that calls the same method of a field           |
|  [13]   | `gen { … }`                                        | `gen_blocks`               | `next` whose fields only remember where it stopped     |

### [01.2]-[LIBRARY]

| [INDEX] | [OPERATION]                      | [FEATURE]                           | [REPLACES]                                                   |
| :-----: | :------------------------------- | :---------------------------------- | :----------------------------------------------------------- |
|  [01]   | `["HOST", "PORT"].try_map(read)` | `array_try_map`                     | `Vec` whose length somebody tests                            |
|  [02]   | `parts.next_chunk::<3>()`        | `iter_next_chunk`                   | Repeated `next`. A short read returns what it got            |
|  [03]   | `items.try_reduce(merge)`        | `iterator_try_reduce`               | Fold with a seed that has no meaning                         |
|  [04]   | `map.try_insert(key, value)`     | `map_try_insert`                    | Lookup before `insert`. The error has the entry and value    |
|  [05]   | `cell.get_or_try_init(open)`     | `once_cell_try`                     | Flag beside the cell. A failure leaves the cell empty        |
|  [06]   | `sync::nonpoison::Mutex`         | `nonpoison_mutex`, `sync_nonpoison` | `lock().unwrap()`. A panic leaves what it had written        |
|  [07]   | `count.checked_cast::<u16>()`    | `integer_casts`                     | `as`, which hides what a value out of range becomes          |
|  [08]   | `Report::new(error)`             | `error_reporter`                    | Loop over `source()`                                         |
|  [09]   | `status.exit_ok()`               | `exit_status_error`                 | Test of `success()` with an error of its own                 |
|  [10]   | `path.normalize_lexically()`     | `normalize_lexically`               | Walk over components. It refuses a `..` that leaves the path |
|  [11]   | `DropGuard::new(value, cleanup)` | Stable                              | Struct with a `Drop` for a single use                        |

### [01.3]-[NOT_READY]

- `generic_const_exprs` puts the whole crate back on the former solver. Compute lengths in [const items](#022-lengths)
- `pattern_types` restricts an integer by a range, and `as` does not read it back. Use `NonZero` or a type with a constructor
- `forget_trait` and `move_trait` have no final contract. Pin what must stay at its address
- `async_drop` gives no result. Closing something that can fail stays a method

[Unstable features](https://doc.rust-lang.org/nightly/unstable-book/index.html) · [Next solver](https://rustc-dev-guide.rust-lang.org/solve/significant-changes.html)

## [02]-[TYPE_PARAMETERS]

Type parameters can hold a fact that otherwise stands in a field, a name or a test at every use: which kind of thing an ID names, how long a digest is, which stage a step reached.

### [02.1]-[KINDS]

IDs of apps, machines and environments are names under one grammar. With the kind as a const parameter, one type has their rules once, and a machine's ID in the place of an app's does not compile:

```rust
#![feature(min_adt_const_params)]

use core::marker::ConstParamTy;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ConstParamTy)]
pub enum Kind {
    App,
    Machine,
    Environment,
}

impl Kind {
    const fn reserved(self) -> Option<&'static str> {
        match self {
            Self::Environment => Some("local"),
            Self::App | Self::Machine => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Id<const KIND: Kind>(String);

impl<const KIND: Kind> TryFrom<String> for Id<KIND> {
    type Error = String;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        match KIND.reserved() {
            Some(reserved) if reserved == name => Err(name),
            Some(_) | None => Ok(Self(name)),
        }
    }
}
```

`Id<{ Kind::App }>` and `Id<{ Kind::Machine }>` replace a newtype per kind with the same implementations each. What differs between kinds is a `const fn` of the kind. Conversions that only some kinds have are implementations for those, and a generic function asks for them with `where for<'id> Address: From<&'id Id<KIND>>`.

Each kind in use compiles on its own, and `const { assert!(…) }` in a generic body refuses a parameter out of range right then. Take the kind as an argument when it is chosen at run time or when the calls share all their work.

### [02.2]-[LENGTHS]

Digests from a registry and from a file compare when their widths agree. An associated constant as the length of an array lets the compiler decide that, behind `dyn` too:

```rust
#![feature(gca_min_const_items, gca_const_items)]

use core::gca;

pub trait DigestSource {
    const WIDTH: usize;

    fn digest(&self) -> [u8; gca!(Self::WIDTH)];
}

pub fn agree<const WIDTH: usize>(sources: [&dyn DigestSource<WIDTH = { WIDTH }>; 2]) -> bool {
    let [left, right] = sources.map(|source| source.digest());
    left == right
}
```

SHA-256 beside SHA-512 fails to compile, where a `Vec<u8>` for each is unequal at run time and looks like a changed file. With `DigestSource<const WIDTH: usize>`, one source could implement more than one width.

| [INDEX] | [NEED]                              | [FEATURE]              | [FORM]                                                   |
| :-----: | :---------------------------------- | :--------------------- | :------------------------------------------------------- |
|  [01]   | Enum or struct as a const parameter | `min_adt_const_params` | `#[derive(ConstParamTy)]`                                |
|  [02]   | Const item with parameters          | `generic_const_items`  | `const NEXT<const N: usize>: usize = N + 1;`             |
|  [03]   | Item that computes its value        | `gca_const_items`      | `[u8; gca!(NEXT::<N>)]`                                  |
|  [04]   | Item the type system sees through   | `gca_min_const_items`  | `gca!(…)` as the right-hand side                         |
|  [05]   | Constructor around a parameter      | `gca_adts`             | `gca!(Window { width: N, overlap: true })`               |
|  [06]   | Trait method in a constant          | `const_trait_impl`     | `const impl Trait for T`, with the bound `[const] Trait` |

- Expect rows 02 to 05 to warn as incomplete, and state `gca_min_const_items` beside `gca_const_items`
- Name an item for a sum. `gca!(N + 1)` is refused, as only paths and constructors stand there
- Take equal lengths from one item. Generic code compares items and arguments and reads no body, so it cannot tell that separate items both give 32

[Generic const arguments](https://blog.rust-lang.org/inside-rust/2026/10/02/generic-const-args-and-you/) · [Associated const equality](https://github.com/rust-lang/rust/issues/151972)

### [02.3]-[STAGES]

Planned steps name the machine they run on, and running ones need its address. A parameter for the field that changes makes a type of each stage:

```rust
#![feature(type_changing_struct_update)]

use core::net::IpAddr;
use core::time::Duration;
use std::collections::BTreeMap;

struct Step<Target> {
    target: Target,
    within: Duration,
    after: Vec<String>,
}

impl Step<String> {
    fn resolve(self, machines: &BTreeMap<String, IpAddr>) -> Result<Step<IpAddr>, Self> {
        match machines.get(&self.target) {
            Some(&target) => Ok(Step { target, ..self }),
            None => Err(self),
        }
    }
}
```

`..self` moves the fields that keep their type. Operations that connect are written for `Step<IpAddr>` alone, so nobody can call them early or test for an address again. An `Option<IpAddr>` beside the name would need that test at every use, and a second struct would repeat the fields.

- Consume the value whose stage ends. A former stage that still exists can be used twice
- Give the value back in the error, as `resolve` does, when a caller can retry or choose another way
- Name the stage by a marker type (`Client<Authenticated>`) only when it brings no data
- Take an enum when nobody knows the stage before run time, as with a stage read from the state

### [02.4]-[MARKERS]

Logs of events hold sealed bytes and no event, yet reading one gives events of a single type. `PhantomData` states what a type does with a parameter that none of its fields has:

| [INDEX] | [FORM]                    | [MEANING]                      | [EFFECT]                                       |
| :-----: | :------------------------ | :----------------------------- | :--------------------------------------------- |
|  [01]   | `PhantomData<fn() -> T>`  | Gives out a `T` (`Log`)        | Longer-lived `T` fits where a shorter one does |
|  [02]   | `PhantomData<fn(T)>`      | Takes a `T` (`Appender`)       | Opposite direction                             |
|  [03]   | `PhantomData<fn(T) -> T>` | Gives and takes it (`Channel`) | Exactly this `T`                               |
|  [04]   | `PhantomData<T>`          | Owns a `T` behind a pointer    | `Send`, `Sync` and drop check of `T`           |

Function pointers are `Send` and `Sync` whatever they name. With `PhantomData<Event>`, a log of events that hold an `Rc` could not cross threads, although it holds none.

- Use row 03 for a handle whose identity is `TypeId::of::<T>()`. `fn(&str)` coerces to `fn(&'static str)`, which has another ID
- Write `Clone` or `PartialEq` of such a type by hand. Derives ask for `T: Clone`, also when only a marker names `T`

[Variance](https://doc.rust-lang.org/reference/subtyping.html) · [TypeId and variance](https://doc.rust-lang.org/std/any/struct.TypeId.html#danger-of-improper-variance)

## [03]-[TRAITS]

Decide who selects the implementation and when. That decides the form.

| [INDEX] | [SELECTED_BY]                                       | [FORM]                       | [COST]                                   |
| :-----: | :-------------------------------------------------- | :--------------------------- | :--------------------------------------- |
|  [01]   | Value among cases this repository owns              | `enum` and `match`           | Size of the largest case                 |
|  [02]   | Type the caller has                                 | Generic parameter            | Code for each type                       |
|  [03]   | Account at run time, among suppliers anyone can add | `&dyn Supplier<T>`           | Indirect call, allocation per async call |
|  [04]   | Setting that holds for a whole run                  | `fn` pointer, prepared value | Indirect call, one decision              |
|  [05]   | List of types that all have to be visited           | [Visitor](#033-visitors)     | Code for each type                       |

### [03.1]-[ASSOCIATED_TYPES]

Callers choose the arguments of a trait, and implementations choose its associated types. With a lifetime, an associated type says for each implementation what its value borrows. Logins read secrets, and some give out a client that outlives them while others give out the secret itself:

```rust
use std::collections::BTreeMap;

struct Secrets(BTreeMap<String, String>);

trait Login {
    type Client<'secret>;

    fn open(secrets: &Secrets) -> Option<Self::Client<'_>>;
}

struct Postgres;

impl Login for Postgres {
    type Client<'secret> = &'secret str;

    fn open(secrets: &Secrets) -> Option<&str> { secrets.0.get("PGPASSWORD").map(String::as_str) }
}

fn lasting<L, Client>(secrets: Secrets) -> Option<Client>
where L: for<'secret> Login<Client<'secret> = Client> {
    L::open(&secrets)
}
```

`lasting` drops the secrets and returns the client. Its bound asks for one client type at every lifetime, and only a type that borrows nothing from the secrets is that. `lasting::<Postgres, _>` does not compile. A cache with this bound can never hold a borrowed password, and no login has to say so.

- Bind inside (`for<'secret> …`) for a relation that holds at each call. `Client<'static> = Client` would ask for secrets that live forever
- Give inputs such a type too. With `type Request<'input>`, one resource borrows its specification, another takes a number, and neither is cloned
- Constrain the associated type in the bound: `L: for<'secret> Login<Client<'secret>: Clone>`

### [03.2]-[TRAIT_OBJECTS]

Suppliers implement how an object is found. What follows from that has to be the same for all of them, so it belongs to the trait object itself:

```rust
trait Supplier<T> {
    fn find(&self, id: &str) -> Option<T>;
}

impl<T> dyn Supplier<T> + '_ {
    fn require(&self, id: &str) -> Result<T, String> { self.find(id).ok_or_else(|| format!("{id} is absent")) }
}
```

No supplier can replace `require`. As a provided method, it could be overridden in one of them, and as a function it would need its own name and import. `+ '_` includes suppliers that borrow, such as a client over a connection.

- `Box<dyn Supplier<T>>` means `'static`. Write `Box<dyn Supplier<T> + 'env>` for one that borrows from its environment
- `&'call (dyn Supplier<T> + 'env)` keeps the loan of the handle apart from what the supplier borrows
- `&dyn Supplier<T>` coerces to `&dyn Scope`, its supertrait, so no method has to return it

### [03.3]-[VISITORS]

Closures take one type of argument, so none can receive every operation of the engine with its own input and output. A trait with a generic method can:

```rust
trait Operation {
    const NAME: &'static str;

    type Output;
}

trait Visitor {
    fn visit<O: Operation>(&mut self);
}

struct Names(Vec<&'static str>);

impl Visitor for Names {
    fn visit<O: Operation>(&mut self) { self.0.push(O::NAME); }
}

fn each(visitor: &mut impl Visitor) {
    visitor.visit::<Plan>();
    visitor.visit::<Apply>();
}
```

`Plan` and `Apply` implement `Operation`, and `each` is the only list of them. Commands, MCP tools and the operations of the SDKs are one visitor each, and every one of them sees the types of an operation, from which it derives its parser or schema. A list of `Box<dyn …>` loses these types, and a list per interface forgets an entry.

### [03.4]-[AUTO_TRAITS]

Definitions can hold a password, or a URL with one. An auto trait belongs to every type whose fields all have it, so one line per secret keeps each report that contains it away from the output, at any depth:

```rust
#![feature(auto_traits, negative_impls)]

use core::fmt::Display;

auto trait Printable {}

struct Password(String);

impl !Printable for Password {}

struct Withheld<T>(T);

impl<T> Printable for Withheld<T> {}

fn render(report: &(impl Display + Printable)) -> String { report.to_string() }
```

New fields need no attention, as a report that gains a `Password` stops compiling at `render`. `Withheld` has the trait for any content, as it prints none. Searching printed output for secrets finds those that one case happens to print.

- Trait objects have the auto traits they state and no other. An error with a `Box<dyn Error>` inside needs an implementation by hand
- `impl !Trait for Type {}` is also a promise to other crates. Without it, they must expect the owner to add the implementation

### [03.5]-[COHERENCE]

One implementation at most may fit a type. [Crates](../architecture/Rust.md#01-crates) says where it can stand.

- Implementations for every `T: Iterator` exclude one for a certain iterator. Under `min_specialization`, a `default fn` in them can be replaced
- Selection sees types alone. Conditions on a value stay in the body
- `&T`, `&mut T`, `Box<T>` and `Pin<T>` count as `T` when the compiler asks whose type it is. `Vec<T>` and `Arc<T>` are foreign

[Auto traits](https://doc.rust-lang.org/nightly/unstable-book/language-features/auto-traits.html) · [Coherence](https://doc.rust-lang.org/reference/items/implementations.html#trait-implementation-coherence) · [Object lifetimes](https://doc.rust-lang.org/reference/lifetime-elision.html#default-trait-object-lifetimes)

## [04]-[BORROWS]

### [04.1]-[LENT_ITEMS]

Requests answer with items that borrow from what they just read, and the output takes them one at a time. Let the request call the output, and let it say what an item borrows:

```rust
use core::fmt::Display;
use std::io::{self, Write};

trait Request: Sized {
    type Item<'answer>: Display;

    fn answer(self, reply: &mut dyn Reply<Self>) -> io::Result<()>;
}

trait Reply<R: Request> {
    fn send(&mut self, item: R::Item<'_>) -> io::Result<()>;
}

struct Lines<W>(W);

impl<R: Request, W: Write> Reply<R> for Lines<W> {
    fn send(&mut self, item: R::Item<'_>) -> io::Result<()> { writeln!(self.0, "{item}") }
}

struct Log(String);

impl Request for Log {
    type Item<'answer> = &'answer str;

    fn answer(self, reply: &mut dyn Reply<Self>) -> io::Result<()> { self.0.lines().try_for_each(|line| reply.send(line)) }
}
```

Each item is borrowed for one `send`, so the request can reuse its buffer for the next. `Vec<String>` copies every line and prints nothing before the last one. A stream works for items that are owned or borrow from something older than the stream.

- Return the borrow from the call when the reader sets the pace: `fn next(&mut self) -> io::Result<Option<&[u8]>>`. `Iterator::Item` cannot name it
- Decode with `T: Deserialize<'de>` from input the caller keeps, and with `T: DeserializeOwned` from a buffer that goes

### [04.2]-[PATTERNS]

Containers send their outputs in frames with a header of eight bytes: the stream, padding and the length. An array pattern accounts for all of them:

```rust
enum Stream {
    Stdout,
    Stderr,
}

struct Frame<'bytes> {
    stream: Stream,
    content: &'bytes [u8],
    rest: &'bytes [u8],
}

struct UnknownStream(u8);

fn frame(bytes: &[u8]) -> Result<Option<Frame<'_>>, UnknownStream> {
    let Some((&[stream, _, _, _, length @ ..], rest)) = bytes.split_first_chunk::<8>() else { return Ok(None) };
    let stream = match stream {
        0 | 1 => Stream::Stdout,
        2 => Stream::Stderr,
        unknown => return Err(UnknownStream(unknown)),
    };
    Ok(rest.split_at_checked(u32::from_be_bytes(length) as usize).map(|(content, rest)| Frame { stream, content, rest }))
}
```

`length` is a `[u8; 4]`, as the compiler counts what is left of eight bytes. Neither an index nor a conversion can fail. `Ok(None)` waits for more bytes, and the content borrows the buffer it came in.

- `_` and `..` leave a field where it is, and a name moves it. Types with a `Drop` give up no field, so take it with `Option::take` or `mem::take`
- Arms with a guard prove nothing about the cases that are left. Ranges and slice patterns do
- Write `&` in front of the whole pattern, as above, or nowhere. Edition 2024 refuses it inside a pattern that already looks through a reference
- Temporaries of a scrutinee live as long as the `match`. `match cache.lock().get(&key)` holds the lock through every arm, also over an `await`

### [04.3]-[LOANS]

- Destructure `let Self { lines, output, .. } = self` to use both fields at once. Closures borrow the fields they name, methods all of `self`
- Let the `None` arm of `match sessions.get_mut(&key)` insert into the map, also when the other arm returns the entry. It needs no `contains_key`
- Ask for fields with `&mut view_type!(Session.{ lines, output })`, lent by `view_projection!` with the same list (`view_types`). The rest stays free
- `move` says how values enter a closure, and its body decides between `Fn`, `FnMut` and `FnOnce`. One that only reads can be called again

[Closure types](https://doc.rust-lang.org/reference/types/closure.html) · [Associated type families](https://doc.rust-lang.org/reference/items/associated-items.html#associated-types) · [Temporary scopes](https://doc.rust-lang.org/reference/destructors.html#temporary-scopes) · [Patterns in edition 2024](https://doc.rust-lang.org/edition-guide/rust-2024/match-ergonomics.html)

## [05]-[FUTURES]

### [05.1]-[BOUNDS]

`async fn` in a trait promises nothing about its future, so a generic caller cannot spawn it. Say who needs more:

| [INDEX] | [FORM]                                                  | [EFFECT]                                                        |
| :-----: | :------------------------------------------------------ | :-------------------------------------------------------------- |
|  [01]   | `fn read(&self) -> impl Future<Output = T> + Send;`     | Every implementation must be `Send`                             |
|  [02]   | `S: Store<read(..): Send>` under `return_type_notation` | One caller asks for it, and local implementations stay possible |
|  [03]   | `BoxFuture<'a, T>`, as `#[async_trait]` writes it       | Works behind `dyn`, with an allocation per call                 |
|  [04]   | `command: impl AsyncFn(&mut Step, &Stage) -> T`         | Future may borrow the arguments of its call and the closure     |

With `impl Fn(&Stage) -> F` and `F: Future`, the caller fixes one future type before any borrow exists, so that future cannot hold the stage. `AsyncFn` has a future type for each call. After an `AsyncFnMut` call, the next one waits until that future has ended.

Values that live over an `await` are part of the future. An `Rc` or the guard of a lock takes `Send` from it. Read under the guard in a block, and leave the block with the values.

### [05.2]-[CANCELLATION]

Dropping a future ends it at its current `await`. What it owned by then is lost, so give a value away in the same poll that is certain to deliver it:

```rust
use core::mem::take;

use tokio::sync::mpsc::Sender;
use tokio::sync::mpsc::error::SendError;

async fn enqueue<T>(sender: &Sender<Vec<T>>, batch: &mut Vec<T>) -> Result<(), SendError<()>> {
    sender.reserve().await?.send(take(batch));
    Ok(())
}
```

Cancelled while it waits for room, `enqueue` leaves the batch with its caller and loses a place in the queue. `sender.send(take(batch)).await` would lose the batch.

- `Receiver::recv`, `JoinSet::join_next` and `Lines::next_line` lose nothing in a `select!`. `read_exact` and `read_line` lose what they had read
- Pin work that has to outlive one wait: `let mut work = pin!(work)`, then `timeout(limit, work.as_mut())`. The next wait continues it
- Move an owned permit into the task that sends later. A borrowed one ends with its sender

[Cancellation of a caller](../functional/Rust.md#082-cancellation) has the form for work that needs a cleanup.

### [05.3]-[POLLING]

`select!` has a fixed number of branches. Poll a list by hand:

```rust
use core::future::poll_fn;
use core::task::Poll;
use std::io;

use tokio::signal::unix::{SignalKind, signal};

fn wait_for_signal(kinds: impl IntoIterator<Item = SignalKind>) -> io::Result<impl Future<Output = SignalKind> + Send + 'static> {
    let mut listeners = kinds.into_iter().map(|kind| signal(kind).map(|listener| (kind, listener))).collect::<Result<Vec<_>, _>>()?;
    Ok(poll_fn(move |context| {
        let received = listeners.iter_mut().find_map(|(kind, listener)| listener.poll_recv(context).is_ready().then_some(*kind));
        received.map_or(Poll::Pending, Poll::Ready)
    }))
}
```

`wait_for_signal` is not `async`, so it listens from the call, where `ctrl_c()` listens from its first poll. Called before the program reports ready, it misses no signal.

- Return `Pending` only after something has the waker. Here every listener was polled and keeps it, as the search ends early at a ready one alone
- Register the waker, then read the state another thread writes. In the other order, a change in between wakes nobody
- Wakes can come without a result and can merge. Look at the state again each time
- Pass the same context to a wrapped reader, with `Pin::new(&mut self.inner)` while it is `Unpin`. Keep one that is not in a `Pin<Box<…>>`
- Never poll a future again after `Ready`

### [05.4]-[RELEASE]

Locals are dropped in reverse order, and fields in the order of their declaration, after the `Drop` of their struct. Declare a session above the connection it runs on.

- `DropGuard::new(terminal, reset)` undoes a change on every way out, and `DropGuard::dismiss(guard)` keeps it
- Coerce the cleanup of a guard in a field to a function pointer (`DropGuard<Session, fn(Session)>`), as closures have no name
- Forgetting a guard is safe code. Nothing may depend on its end for soundness, or for a step that must happen

[Return type notation](https://github.com/rust-lang/rust/issues/109417) · [Pinning](https://doc.rust-lang.org/std/pin/#projections-and-structural-pinning) · [Polling](https://doc.rust-lang.org/std/future/trait.Future.html#tymethod.poll) · [Cancel safety in select](https://docs.rs/tokio/latest/tokio/macro.select.html#cancellation-safety) · [Drop order](https://doc.rust-lang.org/reference/destructors.html)

## [06]-[MACROS]

Write a macro where names or items differ and neither a function, a trait nor a const parameter can take the difference. The strongest ones are tables: `operations!` and `logins!` state each fact once and write its implementations from it.

### [06.1]-[DERIVES]

Renames in a definition have to reach every address the state recorded. A `derive()` rule reads the fields from the declaration:

```rust
#![feature(macro_derive)]

macro_rules! Rename {
    derive() ($visibility:vis struct $name:ident { $($seen:vis $field:ident: $type:ty),+ $(,)? }) => {
        impl Rename for $name {
            fn renamed(self, renames: &Renames) -> Self { Self { $($field: self.$field.renamed(renames)),+ } }
        }
    };
}

#[derive(Rename)]
struct Route {
    host: Domain,
    target: Address,
}
```

`Address` answers with its new name, and `Domain` with itself. A field added to `Route` takes part at once, and one whose type has no `Rename` does not compile. In a table that lists fields beside the types and ends in `..self`, a forgotten field keeps its old address without a word.

- `derive()` leaves the item and adds to it. `attr(…)` rules (`macro_attr`) take arguments and replace the item
- Match `$(#[$attribute:meta])*` in front of items and fields that have attributes, as the rule gets those too
- Compute in the expansion: `${count($field)}` and `${index()}` (`macro_metavar_expr`), `${concat(set_, $field)}` (`macro_metavar_expr_concat`)
- Pass `tt`, `ident` or `lifetime` on to another macro. What `expr` or `ty` matched is one piece there, which no pattern can open
- Put `#[diagnostic::on_unimplemented(message = "…")]` on a trait whose absence is a mistake of the caller, and say what to write
- Put `#[track_caller]` on helpers that assert, so that the failure names the case. A function pointer to one names the helper

### [06.2]-[HYGIENE]

Locals and labels of a macro mean what they meant where it was written. Every other name is looked up where it is called.

- Spell paths of our own as `$crate::build::Build`. Each segment has to be visible to the caller
- Re-export a dependency's type and name it through `$crate`. `::serde_json::Value` compiles only for a caller with that dependency
- `#[macro_export]` puts a macro at the crate root, whatever module declares it
- `::core::env!("CARGO_PKG_NAME")` in an expansion gives the package of the caller, and in a function ours
- `cfg!(…)` is a value, so both branches have to compile. `cfg_select!` drops the other one before its names are looked up

### [06.3]-[REFLECTION]

`macro_rules!` sees tokens and no types. `type_info` reads a type the compiler has selected, in a constant, and declares nothing. It gives a generator the names and documentation of fields without a macro around the declaration:

```rust
#![feature(type_info)]

use core::any::TypeId;

fn field<T: 'static, const INDEX: usize>() -> (&'static str, &'static [&'static str]) {
    const {
        let field = TypeId::of::<T>().field(0, INDEX);
        (field.name(), field.docs())
    }
}
```

`stringify!($field)` beside `offset_of!` pins a single name to an existing field, and reflection reads all of them. Variant 0 is the struct itself.

- Bound the index with `variants()` and `fields(variant)`. One out of range fails to compile
- Renaming a field changes the name reflection gives. Formats need names of their own
- `reflected_attrs()` returns attributes of a registered tool as text, which its reader parses

[Derive rules](https://rust-lang.github.io/rfcs/3698-declarative-derive-macros.html) · [Attribute rules](https://rust-lang.github.io/rfcs/3697-declarative-attribute-macros.html) · [Hygiene](https://doc.rust-lang.org/reference/macros-by-example.html#hygiene) · [Reflection](https://github.com/rust-lang/rust/issues/146922)

## [07]-[UNSAFE_CODE]

Handlers of signals, the child between `fork` and `exec`, and descriptors that somebody else owns need `unsafe`. Take the operation from `rustix` or `tokio` where they have it. Keep a block to the call that needs it, and state in `#[expect(unsafe_code, reason = "…")]` why its condition holds.

- Call in a handler or `pre_exec` only what is safe there (`write`, `fcntl`, `raise`). An interrupted or copied thread can hold the allocator's lock
- Keep the state of a handler in atomics, and neither allocate, lock nor log in it
- `BorrowedFd::borrow_raw` promises that the descriptor stays open for the borrow. Take it out of its shared place first, so that nobody closes it
- Call `assume_init` on a `MaybeUninit` after the call that fills it reported success
- Pass a handler to C as `(handler as *const ()).expose_provenance()` where it takes an integer
- Read bytes of a protocol with `from_be_bytes`, never through a struct. Rust orders its fields per build, and `repr(C)` leaves padding between them

[Undefined behavior](https://doc.rust-lang.org/reference/behavior-considered-undefined.html) · [Functions safe in a handler](https://man7.org/linux/man-pages/man7/signal-safety.7.html) · [Provenance](https://doc.rust-lang.org/std/ptr/index.html#exposed-provenance)

## [08]-[PROGRAMS]

### [08.1]-[ENTRY]

- `Parser::parse` ends the process for `--help` and wrong usage. `try_parse` returns both, for a program that words them itself
- Parser defaults hide whether somebody chose the value. Keep an `Option` where a lower source may still decide, or ask `ArgMatches::value_source`
- `main` prints a returned error with `Debug`. Print its chain with `Report` and return an `ExitCode`
- Return from `main` to end. `process::exit` skips the destructors of every thread
- Treat `BrokenPipe` on standard output as the end of the reader, as with `| head`, and on any other stream as a failure

### [08.2]-[RUNTIME]

Programs own the runtime, and a library returns futures or spawns on the one its caller runs. Build it with `Builder` after the arguments are known, as `#[tokio::main]` fixes its form before.

- Tasks of a current-thread runtime make progress inside `block_on` alone. Those of a multithreaded one go on between calls
- `block_on` in a worker of a runtime panics
- Nothing cancels `spawn_blocking`, and `Runtime::shutdown_timeout` limits the wait for it alone. Run work that can hang in a process of its own
- Join the tasks of a `JoinSet` one by one to keep a failure. `shutdown` waits and drops their results, and a dropped set waits for none
- Close a receiver to end its intake, then read until `None`. Senders that hold a permit still deliver
- Carry why the program stops, such as a request or a lost worker, through the drain to its exit status

[Termination](https://doc.rust-lang.org/std/process/trait.Termination.html) · [Runtime](https://docs.rs/tokio/latest/tokio/runtime/struct.Runtime.html) · [Shutdown](https://tokio.rs/tokio/topics/shutdown)

## [09]-[COMPILER]

Ask the compiler for the stage that decides the question. Flags follow `cargo rustc -p <package> --lib --`.

| [INDEX] | [QUESTION]                                         | [FLAG]                              |
| :-----: | :------------------------------------------------- | :---------------------------------- |
|  [01]   | What did a macro write                             | `-Zunpretty=expanded`               |
|  [02]   | How long does a loan or a temporary live           | `-Zdump-mir=<function>`             |
|  [03]   | Which types was a generic function compiled for    | `-Zprint-mono-items`                |
|  [04]   | Did an abstraction disappear in optimized code     | `--emit=llvm-ir`                    |
|  [05]   | Is a refused program a changed rule or our mistake | `-Znext-solver=no`, `-Zpolonius=no` |
|  [06]   | Why is a future not `Send` when its values are     | `-Zhigher-ranked-assumptions`       |

Futures over borrowed values can fail that proof with `higher-ranked lifetime error`, for want of a lifetime relation the compiler knew and dropped. Row 06 keeps it, at the price of the former trait solver, so it answers the question and stays out of `.cargo/config.toml`. When it helps, the code is sound: own the value, or box the inner future where its lifetimes are still named.

Expanded code has lost its hygiene, so it can fail to compile where the macro did not. Measure speed as [benchmarks](../benchmarks/rust.md) says, and read row 04 to explain it.

[Stages of the compiler](https://rustc-dev-guide.rust-lang.org/overview.html) · [Instances](https://rustc-dev-guide.rust-lang.org/backend/monomorph.html) · [Borrow checking](https://rustc-dev-guide.rust-lang.org/borrow_check.html)
