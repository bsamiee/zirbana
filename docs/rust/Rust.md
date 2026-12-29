# [RUST]

Construct the operation at the point where its inputs become known. A format selected at startup belongs in a prepared decoder. When the format varies per packet, a packet enum can retain the data each format supplies. Each branch should consume evidence or supply an outcome that the next stage still needs. Decide who owns each resource before acquiring it and who can recover it after failure or cancellation.

Use [Functional Rust](../functional/Rust.md) for pure transformations and [Rust architecture](../architecture/Rust.md) for crate and public module design.

## [01]-[ALGEBRAS]

### [01.1]-[PROGRAM_SIGNATURE]

Define the recursive operations once when a program can run against different interpreters. Here `Layer<A>` describes one operation and its children. Its `map` changes what each child represents, from a shared node to a result or a seed for further expansion. The traversal runs outside the interpreter for each operation.

```rust
use std::rc::Rc;

enum Layer<A> {
    Disk(f64),
    Translate([f64; 2], A),
    Union(A, A),
}

impl<A> Layer<A> {
    fn map<'a, B>(&'a self, mut child: impl FnMut(&'a A) -> B) -> Layer<B> {
        match self {
            Self::Disk(r) => Layer::Disk(*r),
            Self::Translate(delta, a) => Layer::Translate(*delta, child(a)),
            Self::Union(a, b) => Layer::Union(child(a), child(b)),
        }
    }
}

fn motif<A: Clone>(mut algebra: impl FnMut(Layer<A>) -> A, r: f64, delta: [f64; 2]) -> A {
    let disk = algebra(Layer::Disk(r));
    let translated = algebra(Layer::Translate(delta, disk.clone()));
    algebra(Layer::Union(disk, translated))
}

struct Node(Layer<Rc<Node>>);

fn support([x, y]: [f64; 2], layer: Layer<f64>) -> f64 {
    match layer {
        Layer::Disk(r) => r * x.hypot(y),
        Layer::Translate([dx, dy], h) => x.mul_add(dx, y.mul_add(dy, h)),
        Layer::Union(a, b) => a.max(b),
    }
}

fn compile(r: f64, delta: [f64; 2], direction: [f64; 2]) -> (Rc<Node>, f64) {
    motif(
        |layer: Layer<(Rc<Node>, f64)>| {
            (
                Rc::new(Node(layer.map(|(node, _)| Rc::clone(node)))),
                support(direction, layer.map(|(_, h)| *h)),
            )
        },
        r,
        delta,
    )
}
```

`motif` is a final encoding parameterized by an algebra and its carrier `A`. The first component of `compile` returns an initial representation for inspection or lowering. The second is the support in the supplied direction. The disk algebra runs once and `Rc::clone` duplicates only a handle. Both graph edges refer to the same disk node. A scalar-only algebra needs no node allocations. A carrier with effectful `Clone` must supply its own sharing contract.

For exact arithmetic, the support function `h(S,d) = sup { d · p | p ∈ S }` maps union to maximum and translation to addition of a dot product. The implementation rounds finite operations and assumes nonnegative radii and finite intermediates. Axis directions give a bounding box. All directions recover the closed convex hull. A union of disjoint disks and its filled hull have identical supports despite disagreeing on membership in the gap. Taking the minimum of a pair of supports only bounds their intersection's support from above.

On a finite tree, the banana split law equates a pure product fold with the pair of separate folds. Failure and emission order can change when combining effectful algebras. Extension traits over a common carrier let callers require new operations independently of interpreters for the original signature. Adding a variant to the enum makes every exhaustive interpreter account for it. [Typed final interpreters](https://okmij.org/ftp/tagless-final/) · [Tupling and recursion laws](https://maartenfokkinga.github.io/utwente/mmf91m.pdf)

### [01.2]-[INDEXED_BINDING]

Generic associated types (GATs) can index a carrier by object-language type. The branch takes a Boolean expression and alternatives with one common result type. The binder supplies one represented variable to a host closure.

```rust
trait Terms {
    type Expr<T>;

    fn bind<T, U>(
        &self, value: Self::Expr<T>, body: impl FnOnce(Self::Expr<T>) -> Self::Expr<U>,
    ) -> Self::Expr<U>;

    fn choose<T>(
        &self,
        condition: Self::Expr<bool>,
        yes: impl FnOnce() -> Self::Expr<T>,
        no: impl FnOnce() -> Self::Expr<T>,
    ) -> Self::Expr<T>;

    fn positive(&self, x: &Self::Expr<i64>) -> Self::Expr<bool>;
    fn add(&self, a: &Self::Expr<i64>, b: &Self::Expr<i64>) -> Self::Expr<i64>;
    fn zero(&self) -> Self::Expr<i64>;
}

fn double_positive<L: Terms>(terms: &L, input: L::Expr<i64>) -> L::Expr<i64> {
    terms.bind(input, |x| {
        terms.choose(terms.positive(&x), || terms.add(&x, &x), || terms.zero())
    })
}
```

With `type Expr<T> = T`, an evaluator calls only the selected thunk. With `type Expr<T> = NodeId<T>`, a compiler gives both uses of `x` one definition, builds both blocks and emits a conditional transfer. The target executes one block. A host effect inside a thunk can therefore run when building either block. An effect expressed as an operation in the signature gets the interpreter's execution semantics. This representation of the object-language binder by a host function is higher-order abstract syntax (HOAS). `FnOnce` limits host invocations of the body, and the carrier decides whether the type index remains distinct and whether a reference to a bound value can be reused. [Associated type families](https://doc.rust-lang.org/reference/items/associated-items.html#associated-types) · [Typed final interpreters](https://okmij.org/ftp/tagless-final/)

### [01.3]-[FOLDS_AND_FUSION]

```rust
fn hylo<S, A>(seed: &S, expand: &impl Fn(&S) -> Layer<S>, reduce: &impl Fn(Layer<A>) -> A) -> A {
    reduce(expand(seed).map(|child| hylo(child, expand, reduce)))
}
```

Hylomorphisms compose expansion and reduction without storing the intermediate tree. The call `hylo(&root, &|&node| node.0.map(Rc::as_ref), &|layer| support(direction, layer))` uses a borrowed `root: &Node` and gives a catamorphism over the unfolded tree. It visits the disk in `motif` twice because both edges reach that seed. With a fixed direction, a topologically evaluated graph can store one support per node ID. Pushing rotations down into children changes the query direction at each visit, so that interpreter needs a key containing both ID and direction or a carrier representing the whole support function.

| [INDEX] | [SCHEME]                  | [CHILD_EVIDENCE]                  | [APPLICATION]                                  |
| :-----: | :------------------------ | :-------------------------------- | :--------------------------------------------- |
|  [01]   | Paramorphism              | Original subtree and result       | Reuse a child unchanged in a rewrite           |
|  [02]   | Zygomorphism              | Auxiliary summary and main result | Choose a rewrite using the independent summary |
|  [03]   | Histomorphism             | Result annotated with descendants | Consult grandchildren through retained history |
|  [04]   | Anamorphism / apomorphism | Fresh seed or a complete subtree  | Expand a seed or splice an existing subtree    |
|  [05]   | Fold fusion               | `h ∘ a = b ∘ map(h)`              | Replace `h ∘ fold(a)` with `fold(b)`           |

Histories retain results along the traversal. Sharing a node ID still needs an explicit reuse policy. Fusion assumes the pure algebraic laws hold for the implementation. Different overflow behavior can break the equation.

Direct folding with non-tail recursion holds one native activation per pending layer. Defunctionalization replaces pending continuation closures with explicit frames on a program-owned stack. `explicit_tail_calls` allows a compatible tail transfer using `become`. For union, `Visit(Id)` descends, `AfterLeft { right: Id }` records the other subtree, and `Join(f64)` retains the left result while the right runs. A trampoline evaluates those frames at constant native stack depth. An arena of `Layer<Id>` also avoids recursive destruction of owned child links. Interning under structural equality is hash-consing. An e-graph merges equivalent parents under congruence. In `egg`, `Analysis::merge` combines facts about equivalent terms and `Extractor` chooses a representative against a cost model. Equivalent terms describe the same region. Taking the union of distinct regions is a different algebra, even when both operations happen to use `max`. Tree-size extraction charges twice for the shared disk, and floating-point reassociation requires an explicit numeric model. [Recursion schemes](https://maartenfokkinga.github.io/utwente/mmf91m.pdf) · [Explicit tail calls](https://doc.rust-lang.org/nightly/unstable-book/language-features/explicit-tail-calls.html) · [E-class analysis](https://docs.rs/egg/latest/egg/trait.Analysis.html) · [Extraction costs](https://docs.rs/egg/latest/egg/trait.CostFunction.html)

## [02]-[PLACES_AND_PATTERNS]

Place expressions designate storage. Field, dereference, indexing and downcast projections identify subplaces in MIR. A value expression used as a match scrutinee is evaluated into a temporary, while a place scrutinee can bind directly into existing storage. The pattern decides which projected components are borrowed, copied or moved. A wildcard leaves the corresponding place unread, while a named binding can move it. [Place and value contexts](https://doc.rust-lang.org/reference/expressions.html#place-expressions-and-value-expressions) · [Match scrutinees and binding](https://doc.rust-lang.org/reference/expressions/match-expr.html)

Decoders can normalize transport to a borrowed head and tail. `Ok(None)` represents a tombstone, while `Err(Malformed)` rejects input. A fragmented record uses its iterator as the boundary between consumed prefix and untouched suffix.

```rust
enum Record<'a> {
    Inline(&'a [u8]),
    Fragments(&'a [&'a [u8]]),
    Tombstone,
}

struct Data<'a> {
    opcode: u8,
    first: &'a [u8],
    rest: &'a [&'a [u8]],
}

struct Malformed;

fn decode(record: Record<'_>) -> Result<Option<Data<'_>>, Malformed> {
    match record {
        Record::Inline(bytes) => Some((bytes, &[][..])),
        Record::Fragments(parts) => {
            let mut chunks = parts.iter();
            Some((
                *chunks.find(|part| !part.is_empty()).ok_or(Malformed)?,
                chunks.as_slice(),
            ))
        }
        Record::Tombstone => None,
    }
    .map(|(head, rest)| match head {
        [opcode @ 0x80..=0xBF, first @ ..] => Ok(Data {
            opcode: *opcode,
            first,
            rest,
        }),
        _ => Err(Malformed),
    })
    .transpose()
}
```

`find` consumes leading empty fragments and the first nonempty one, then `as_slice` borrows the remainder. The opcode pattern observes the head once. A malformed opcode followed by a valid one still fails. An opcode-only fragment leaves `first` empty and retains the tail. Slice patterns distinguish lengths. `@` binds a projected value in addition to constraining it, and match ergonomics give `opcode` type `&u8`. Edition 2024 restricts `ref`, `ref mut`, `mut` and reference patterns to fully explicit prefixes. Match-arm `if let` guards can bind values computed from the scrutinee. A guard borrows the candidate and defers by-value binding until arm selection. An or-pattern can run the guard on each matching alternative. [Binding modes](https://doc.rust-lang.org/reference/patterns.html#binding-modes) · [Edition 2024 binding rules](https://doc.rust-lang.org/edition-guide/rust-2024/match-ergonomics.html)

Useful patterns cover at least one value that preceding patterns leave uncovered. The compiler checks that ranges and slice shapes cover the input domain. A predicate in a guard can reject its pattern at runtime, so a guarded arm cannot establish coverage by itself. Use a range pattern when the range defines the accepted inputs. Match a `#[non_exhaustive]` enum from another crate with an explicit fallback policy for future variants. [Pattern usefulness](https://rustc-dev-guide.rust-lang.org/pat-exhaustive-checking.html) · [Non-exhaustive types](https://doc.rust-lang.org/reference/attributes/type_system.html#the-non_exhaustive-attribute)

Inside a labeled block, `break 'frame value` supplies its result. A `let else` alternative must diverge before the binding enters scope. `return` selects the function or closure, while a `try` block confines residuals and constructs its carrier from the tail expression. [Labeled block expressions](https://doc.rust-lang.org/reference/expressions/loop-expr.html#labelled-block-expressions) · [Let statements](https://doc.rust-lang.org/reference/statements.html#let-statements) · [Try blocks](https://doc.rust-lang.org/nightly/unstable-book/language-features/try-blocks.html)

### [02.1]-[DECISION_SCOPE]

Carry the value that establishes each decision. A file header can return format-specific parameters together with its type. A membership lookup can return the entry the next stage uses. Repeating the original test recovers evidence the first operation could have retained.

| [INDEX] | [INPUT_VARIES] | [SHAPE]                         | [COST]                            |
| :-----: | :------------- | :------------------------------ | :-------------------------------- |
|  [01]   | Build target   | `#[cfg]` or `cfg_select!`       | One compiled implementation       |
|  [02]   | Caller type    | Generic operation or trait impl | Reachable concrete instantiations |
|  [03]   | Whole run      | Construct a prepared operation  | Setup once, reuse across calls    |
|  [04]   | Whole batch    | Match, then run a typed batch   | One tag decision per batch        |
|  [05]   | Each element   | Match the element's enum        | One semantic choice per element   |

Hoist a match outside a batch when all elements share the choice and the work can stay in the chosen arm. Selecting a `fn` pointer once removes the repeated mode test but leaves an indirect call for each use. Partitioning mixed input into homogeneous batches trades branches for extra passes or storage and can change effects, failure order and output order. Retain the per-element match when that order matters and input arrives mixed. For borrowed parsing, retain the discriminating token or parsed header so the selected decoder can use it without backtracking. Speculative parsing that already traversed a prefix should commit that cursor on success when the parser's contract permits it. [Function pointers](https://doc.rust-lang.org/std/primitive.fn.html) · [Syn cursor forks](https://docs.rs/syn/latest/syn/parse/struct.ParseBuffer.html#method.fork)

## [03]-[TYPE_DISPATCH]

### [03.1]-[PROJECTED_OUTPUTS]

Rust's binary operator model is an open relation `(Self, Rhs) ↦ Output`. A local `Affine` can implement `Mul<Point, Output = Point>`, `Mul<Vector, Output = Vector>` and `Mul<Affine, Output = Affine>` for point action, vector action and composition. The operand types select the implementation. The result type follows from that selection, so implementations differing only in `Output` overlap. The default `Rhs = Self` fills an omitted type argument.

Bind the intermediate type when callers compose operations. `dyn Trait<Input, Output = Value>` keeps both endpoints usable across the dispatch boundary. When intermediate values must also be erased, the next operation needs a contract over that erased representation.

### [03.2]-[WITNESS_INDICES]

Extracting an element from a heterogeneous product changes the remainder's type. Use nested pairs ending in `()`. A head implementation and a tail implementation selected solely by element type overlap whenever the requested type appears at the head and in the tail. Make the proof of position an input to the trait. The constructors `Here` and `There<I>` give disjoint impl heads, and the associated remainder reconstructs the untouched prefix.

```rust
struct Here;
struct There<I>(std::marker::PhantomData<I>);

trait Pluck<T, I>: Sized {
    type Rest;
    fn pluck(self) -> (T, Self::Rest);
}

impl<T, Tail> Pluck<T, Here> for (T, Tail) {
    type Rest = Tail;
    fn pluck(self) -> (T, Tail) {
        self
    }
}

impl<T, H, Tail: Pluck<T, I>, I> Pluck<T, There<I>> for (H, Tail) {
    type Rest = (H, Tail::Rest);

    fn pluck(self) -> (T, Self::Rest) {
        let (value, tail) = self.1.pluck();
        (value, (self.0, tail))
    }
}

fn write<W: std::io::Write, I, C: Pluck<W, I>>(
    capabilities: C, bytes: &[u8],
) -> (std::io::Result<()>, C::Rest) {
    let (mut writer, rest) = capabilities.pluck();
    (writer.write_all(bytes), rest)
}
```

For `write::<File, Here, _>((file, (format, ())), bytes)`, the projection `C::Rest` normalizes to `(Format, ())`. The caller can carry that value into a later operation on the format even after a partial write fails. The file is consumed, so a retry protocol would need the writer and the progress already made in its output. For `(format, (file, ()))`, `There<Here>` derives the same remainder. Repeated occurrences of the same writer type leave unconstrained position inference ambiguous. An explicit index witnesses which authority the operation consumes. These are type-directed projection and HList sculpting. A runtime schema needs runtime membership evidence.

### [03.3]-[HIGHER_RANKED_SUBTYPING]

`fn(&str)` abbreviates `for<'a> fn(&'a str)`. It is a subtype of `fn(&'static str)`, even though both function-pointer types themselves satisfy `'static`. A covariant `Unique<T>` keyed by `TypeId::of::<T>()` can therefore be coerced from one key to another without running the second constructor. The uniqueness invariant fails. A field `PhantomData<fn(T) -> T>` makes the parameter invariant. Its function-pointer type models no owned `T`. If the abstraction also owns or can destroy a `T`, represent that relationship separately so auto traits and drop checking reflect the actual obligations.

| [INDEX] | [FORM]                                          | [MEANING]                                                       |
| :-----: | :---------------------------------------------- | :-------------------------------------------------------------- |
|  [01]   | `<D as Decode<F>>::Record`                      | Select the implementation before projecting its associated type |
|  [02]   | `for<'a> Fn(&'a T) -> &'a U`                    | Preserve the borrow relation at every caller-selected lifetime  |
|  [03]   | `impl Trait` in argument position               | Introduce an independent generic parameter at each occurrence   |
|  [04]   | `Receiver<Target = T>` · `arbitrary_self_types` | Follow a custom receiver chain during nightly method lookup     |

Binding `'a` outside the callable promises the relation for only the selected lifetime. Repeating a named type parameter requires equal argument types. Custom receivers permit lookup even when a wrapper cannot dereference to its target. Adding an inherent method can then introduce a collision.

[Operator projection](https://doc.rust-lang.org/std/ops/trait.Mul.html) · [Indexed plucking in Frunk](https://docs.rs/frunk/latest/frunk/hlist/trait.Plucker.html) · [TypeId variance](https://doc.rust-lang.org/std/any/struct.TypeId.html#danger-of-improper-variance) · [Arbitrary receivers](https://doc.rust-lang.org/nightly/unstable-book/language-features/arbitrary-self-types.html)

## [04]-[CALLABLES_AND_ERASURE]

Naming a generic function with selected type arguments denotes a zero-sized function item with its own type. Early-bound lifetimes participate in the item type, while a late-bound lifetime remains universally quantified at the call. Coercion at a typed binding or at a join of compatible arms can turn distinct function items into a common `fn` pointer. A noncapturing closure can make the same conversion, while a capturing closure needs its environment. An `unsafe extern "C" fn(...)` pointer additionally fixes call safety and ABI. Function-pointer equality is unsuitable as a semantic identifier because code generation can duplicate or merge definitions. [Function item types](https://doc.rust-lang.org/reference/types/function-item.html) · [Function pointers](https://doc.rust-lang.org/std/primitive.fn.html)

```rust
struct Frame<P: ?Sized> {
    sequence: u64,
    payload: P,
}

fn bytes(frame: Box<Frame<[u8]>>) -> Option<(u64, [u8; 4])> {
    <[u8; 4]>::try_from(&frame.payload)
        .ok()
        .map(|bytes| (frame.sequence, bytes))
}
```

Passing a `Box<Frame<[u8; N]>>` to `bytes` structurally unsizes the box at the call. The last field is the only one depending on `P`, so slice metadata holds its original extent in the same allocation. The array conversion requires exactly four bytes and produces an owned array suitable for `u32::from_be_bytes`. A sized tail can also unsize to a dyn-compatible trait and attach vtable metadata. An inline unsized tail differs from a field containing `Box<dyn Trait>`, which stores a separate owner and leaves the containing type sized. Trait-object supertrait upcasts can change vtable metadata. [Composite unsizing and upcasting](https://doc.rust-lang.org/reference/type-coercions.html#unsized-coercions) · [Pointee metadata](https://doc.rust-lang.org/nightly/std/ptr/trait.Pointee.html)

Erased references distinguish the loan lifetime from the object lifetime. In `&'call (dyn Transform + 'env)`, `'call` is the loan of the handle's pointee and `'env` bounds borrows inside the erased concrete type. `&'call dyn Transform` normally infers the object bound from the reference. A return type `Box<dyn Transform>` outside an expression normally defaults to `'static`, even when the outer computation has a shorter borrow. Publish `Box<dyn Transform + 'env>` when a heap-owned interpreter legitimately captures borrowed state. On nightly, `CoerceUnsized` can expose custom pointer coercions, `DispatchFromDyn` governs supported receiver dispatch, and `ptr_metadata` exposes construction and decomposition APIs. `Pointee::Metadata` is `()` for sized values and `usize` for slices. `DynMetadata<dyn Trait>` describes a vtable. Reassembly still requires metadata appropriate to the actual pointee. [Default object lifetime bounds](https://doc.rust-lang.org/reference/lifetime-elision.html#default-trait-object-lifetimes) · [DispatchFromDyn](https://doc.rust-lang.org/nightly/std/ops/trait.DispatchFromDyn.html) · [Pointer assembly](https://doc.rust-lang.org/nightly/std/ptr/fn.from_raw_parts.html)

Choose erasure and storage independently. `&mut dyn Write` supports indirect writes without allocating. Converting an existing `Box<W>` to `Box<dyn Write>` keeps its allocation. Boxing a newly produced nonzero-sized value usually adds one allocation, and boxing each asynchronous call can add one per call. Retaining an enum keeps static calls in each arm, with storage for its largest variant and any required discriminator. Storing many small variants beside a large one can make that stride more expensive than paying indirection for the large payload alone. If only argument adaptation varies by type, keep the generic entry small and share its substantial work in one concrete function. [Trait objects](https://doc.rust-lang.org/reference/types/trait-object.html) · [Monomorphization](https://rustc-dev-guide.rust-lang.org/backend/monomorph.html)

## [05]-[LENDING_FAMILIES]

Front coding lets a dictionary decode `(0, "car"), (3, "t"), (2, "t")` into `car`, `cart`, `cat` in reusable scratch storage. `Iterator::Item` is fixed for an iterator type. A row borrowing the cursor's scratch needs a result family indexed by each exclusive call.

```rust
trait Rows {
    type Error;
    type Row<'a>: AsRef<str>
    where
        Self: 'a;

    fn next(&mut self) -> Result<Option<Self::Row<'_>>, Self::Error>;
}

struct Dictionary<'src> {
    edits: std::slice::Iter<'src, (usize, &'src str)>,
    prefix: String,
}

struct InvalidPrefix(usize);

impl Rows for Dictionary<'_> {
    type Error = InvalidPrefix;
    type Row<'a>
        = &'a str
    where
        Self: 'a;

    fn next(&mut self) -> Result<Option<Self::Row<'_>>, Self::Error> {
        let Self { edits, prefix } = self;
        edits
            .next()
            .map(move |&(keep, suffix)| {
                prefix.get(..keep).ok_or(InvalidPrefix(keep))?;
                prefix.truncate(keep);
                prefix.push_str(suffix);
                Ok(prefix.as_str())
            })
            .transpose()
            .inspect_err(|_| *edits = Default::default())
    }
}

fn visiting<R: Rows, B>(
    mut rows: R,
) -> impl FnMut(&mut dyn FnMut(&str) -> B) -> Result<Option<B>, R::Error> {
    move |visit| rows.next().map(|row| row.map(|row| visit(row.as_ref())))
}

fn first_owned(edits: &[(usize, &str)]) -> Result<Option<Box<str>>, InvalidPrefix> {
    let next: &mut dyn FnMut(&mut dyn FnMut(&str) -> Box<str>) -> _ = &mut visiting(Dictionary {
        edits: edits.iter(),
        prefix: String::new(),
    });
    next(&mut |row| row.into())
}
```

`'src` bounds storage holding the edits. The GAT index bounds one scratch loan, which lasts through the row's last use. An excessive byte offset or a cut through a UTF-8 scalar consumes the edit and exhausts the cursor before another dependent edit can run. The previous prefix remains unchanged. A consumer bound `for<'a> R::Row<'a>: AsRef<str>` on a weaker family can imply `'static` with the default solver. Declaring the capability on each well-formed projection avoids that bound.

This dispatchable GAT rules out `dyn Rows` on stable Rust. `visiting` erases the family through continuation passing. Each `&str` supplied to the callback has a fresh call lifetime and `B` is outside that binder. `first_owned` returns a boxed string that survives both scratch reuse and dictionary destruction. The outer erased callable borrows the adapter for its own call interval. Its hidden concrete closure owns the dictionary, whose captured edits can borrow from `'src`. Neither borrow dictates the lifetime of the owned answer. [GAT bounds](https://doc.rust-lang.org/reference/items/associated-items.html#required-where-clauses-on-generic-associated-types) · [Higher-ranked projection limitation](https://blog.rust-lang.org/2022/10/28/gats-stabilization/) · [Dyn compatibility](https://doc.rust-lang.org/reference/items/traits.html#dyn-compatibility)

Borrow from the allocation that actually supplies the returned bytes. A decoder of `&'de [u8]` can accept `T: Deserialize<'de>` and return a record tied to the caller's input. A decoder that fills and discards an internal buffer needs a result independent of its lifetime. Serde's `DeserializeOwned` means `for<'de> Deserialize<'de>`. Substituting `Deserialize<'static>` asks for a deserializer whose borrow can last forever and fails to express that universal contract. `Deserialize<'de>` also permits ownership when normalization or escape decoding changes the bytes. [Serde deserializer lifetimes](https://serde.rs/lifetimes.html)

## [06]-[SCOPED_CAPABILITIES]

Partition positions need evidence of their index range and partition identity. Private construction ties the index to the immutable table. An invariant lifetime beneath a fresh higher-ranked binder prevents callers from mixing positions from separate invocations, even over the same allocation.

```rust
mod partition {
    use std::marker::PhantomData;

    pub struct Partition<'data, 'id, T> {
        parts: &'data [&'data [T]],
        brand: PhantomData<fn(&'id ()) -> &'id ()>,
    }

    pub struct Slot<'id> {
        index: usize,
        brand: PhantomData<fn(&'id ()) -> &'id ()>,
    }

    pub fn scope<'data, T, R>(
        parts: &'data [&'data [T]],
        use_parts: impl for<'id> FnOnce(Partition<'data, 'id, T>) -> R,
    ) -> R {
        use_parts(Partition {
            parts,
            brand: PhantomData,
        })
    }

    impl<'data, 'id, T> Partition<'data, 'id, T> {
        pub fn resolve(&self, index: usize) -> Option<Slot<'id>> {
            self.parts.get(index).map(|_| Slot {
                index,
                brand: PhantomData,
            })
        }

        pub fn take(&self, slot: Slot<'id>) -> &'data [T] {
            self.parts[slot.index]
        }
    }
}

fn pair<'data, T>(
    left: &'data [&'data [T]],
    right: &'data [&'data [T]],
    [i, j]: [usize; 2],
) -> Option<(&'data [T], &'data [T])> {
    partition::scope(left, |a| {
        partition::scope(right, |b| Some((a.take(a.resolve(i)?), b.take(b.resolve(j)?))))
    })
}
```

Here `PhantomData` places `'id` contravariantly in the function input and covariantly in its output, giving invariance. A shared-borrow marker alone would allow the brands to shorten to a common lifetime. `R` is outside the callback's binder, so it can carry a data slice independent of the brand. Substituting `b.take(a.resolve(i)?)` in `pair` fails even when both inputs refer to the same table. [Subtyping and variance](https://doc.rust-lang.org/reference/subtyping.html) · [GhostCell's generative token](https://docs.rs/ghost-cell/latest/ghost_cell/ghost_cell/struct.GhostToken.html#method.new)

`Slot` is affine. `take` consumes it, and a caller can discard it or resolve a new slot at the same index. Structure-changing operations need a separate rule. A view can retain a loan that prevents reordering, or a mutable arena can attach a generation to reused indices. The brand proves origin and the generation identifies a live occupant. Within a scope, an async continuation can suspend with a brand. Returning that future as `R` still requires a result type independent of the bound brand.

## [07]-[REDUCTIONS]

### [07.1]-[RESUMABLE_SEARCH]

Rows can be absent, contain a malformed endpoint or describe a half-open interval. Search consumes through the first matching interval or first parse failure. Normal exhaustion, a successful stop and failure remain visible to the caller.

```rust
#![feature(try_blocks_heterogeneous)]

use std::num::ParseIntError;
use std::ops::Range;

use itertools::process_results;

fn covering<'a>(
    rows: &mut impl Iterator<Item = Option<[&'a str; 2]>>,
    point: i64,
) -> Result<Option<Range<i64>>, ParseIntError> {
    let spans = rows.flatten().map(|[left, right]| {
        try bikeshed Result<Range<i64>, ParseIntError> { left.parse()?..right.parse()? }
    });
    process_results(spans, |mut spans| spans.find(|span| span.contains(&point)))
}
```

`flatten` skips absent rows before parsing. The typed `try` block confines `?` to that row. `process_results` saves a parse error and presents it as end of input to `find`, which stops at the first hit or first `None`. A later call resumes at the row after the decisive hit or error. Keep the consumer's stop behavior when changing the search. The adaptor does not fuse the underlying iterator, and a consumer that reads after `None` can consume another row or overwrite the saved error. `bikeshed` is provisional syntax. [Heterogeneous try blocks](https://github.com/rust-lang/rust/issues/149488) · [Result cursor](https://docs.rs/itertools/latest/itertools/fn.process_results.html)

Pull a reducing step `(S, B) → ControlFlow<E, S>` back along a projection `A → Option<B>`. Absence returns the incoming state, while a present value reaches the original step. This is contravariance in the input of the consumer. Here the producer skips absence before invoking the consumer. A tree walk can apply the same projection at its visitor boundary. Internal iteration gives the producer traversal control. The borrowed cursor exposes the remaining input to external iteration. Grouping needs a completion operation to emit the last buffered group. In a product consumer, stopping both projections on the first break differs from freezing one result and letting the other continue.

`Try::branch` separates a carrier's output from its colored residual. `Result<T, E>` uses `Result<Infallible, E>`, while `ControlFlow<B, C>` uses `ControlFlow<B, Infallible>`. The uninhabited parameter removes the carrier’s successful output. `FromResidual` governs conversion at the enclosing boundary, including applicable `From` conversions for `Result` errors. Stable `?` and `try_fold` use the protocol for supported carriers. Naming or implementing the generalized traits requires `try_trait_v2`. [Try](https://doc.rust-lang.org/std/ops/trait.Try.html) · [FromResidual](https://doc.rust-lang.org/std/ops/trait.FromResidual.html)

### [07.2]-[SEMIRING_PATHS]

Topological traversal can evaluate `value[v] = ⨁ (value[u] ⊗ weight[u,v])` over incoming edges. The algebra distinguishes combining alternatives from extending a path. Additive zero describes an unreachable vertex and multiplicative one describes the empty path at the source. Distributivity is what permits folding all prefixes into one summary before extending them along a common outgoing edge.

| [INDEX] | [INTERPRETATION]           | [ALTERNATIVE] | [EXTENSION]             | [ZERO_ONE]       |
| :-----: | :------------------------- | :------------ | :---------------------- | :--------------- |
|  [01]   | Boolean reachability       | OR            | AND                     | `false` / `true` |
|  [02]   | Path multiplicity          | Addition      | Multiplication          | 0 / 1            |
|  [03]   | Tropical shortest distance | Minimum       | Addition                | +∞ / 0           |
|  [04]   | Max-plus critical path     | Maximum       | Addition                | −∞ / 0           |
|  [05]   | Viterbi log score          | Maximum       | Addition of log weights | −∞ / 0           |
|  [06]   | Total log mass             | Log-sum-exp   | Addition of log weights | −∞ / 0           |

For min-plus over bounded integers, `Option<Cost>` can distinguish infinity from the greatest finite cost. Its derived order puts `None` first, so a derived `min` picks the wrong answer. Define addition of alternatives explicitly. Decide separately what overflowing a finite extension means. For a pair of parallel edges from the source to one vertex, the path count is 2 and reachability is true. Deduplication before traversal is valid for Boolean reachability and changes the counting program. The counting reduction can factor identical extensions into multiplication by their multiplicity. To count only shortest paths, lift each finite cost to `(cost, ways)`. Extension adds costs and multiplies counts. Choice keeps the cheaper pair and sums counts on a tie. Thus `(5, 2) ⊕ (5, 3) = (5, 5)` and extending by `(2, 4)` yields `(7, 20)`. Lexicographic `min` silently loses 3 prefixes. The lifted choice loses idempotence even though projecting back to distance preserves it. Cycles require another evaluation strategy, and unrestricted path counting can diverge.

### [07.3]-[PARALLEL_FOLDS]

For an ordered segment of charge deltas, the net change and the minimum and maximum prefix sums suffice. The empty prefix counts. Concatenating segments translates every right prefix by the left segment's net change.

```rust
fn concatenate(
    (a, lo, hi): (i128, i128, i128), (b, min, max): (i128, i128, i128),
) -> (i128, i128, i128) {
    (a + b, lo.min(a + min), hi.max(a + max))
}

fn initial_charge(deltas: &[i64], capacity: u64) -> std::ops::RangeInclusive<i128> {
    let (_, lo, hi) = deltas.iter()
        .map(|&d| i128::from(d))
        .map(|d| (d, d.min(0), d.max(0)))
        .fold((0, 0, 0), concatenate);
    -lo..=i128::from(capacity) - hi
}
```

`[3, -5, 2]` and its reverse both net zero. With capacity 5, the forward sequence requires initial charge 2 and the reverse requires 3. Ranges with the lower endpoint above the upper are empty. A segment tree can store the same triples, repair one edited leaf in logarithmic time and read feasibility at the root. `i128` covers the sum of any addressable slice of `i64` on a 64-bit target.

Independent partition summaries compose when `summary(xs ++ ys) = merge(summary(xs), summary(ys))` and the empty summary is an identity. Associativity permits regrouping, commutativity permits permutation, and idempotence permits duplicate contributions. A right-biased latest-update map permits an ordered reduction tree. An unordered reduction needs update timestamps with a deterministic tie-breaker if it is to recover the same winners.

Rayon’s `Producer` divides input, `Consumer` divides the reducing work, `Folder` accumulates within a partition, and `Reducer` joins partition results. `map_init` creates state as work splits. Its cardinality is unrelated to any promise of one scratch buffer per worker. `IndexedParallelIterator` carries exact partition positions. A filtering step loses that guarantee. Exact compaction can instead count by block, prefix-scan block counts, then write each block into a disjoint range.

For reproducible floating-point reductions, a fixed partition tree fixes one rounding schedule. A mathematically associative merge can still round differently when the partitioning changes. Compensated local sums reduce error, but merging those states requires a defined algorithm. A deterministic sum across arbitrary partitions needs stronger arithmetic, such as an exact accumulator for the supported input range and a single final rounding.

[Iterator folding](https://doc.rust-lang.org/std/iter/trait.Iterator.html#method.try_fold) · [Semiring parsing](https://aclanthology.org/J99-4004/) · [Rayon plumbing](https://docs.rs/rayon/latest/rayon/iter/plumbing/index.html) · [Parallel scans](https://www.cs.cmu.edu/~guyb/papers/Ble93.pdf)

## [08]-[EVENT_STREAMS]

### [08.1]-[CHANGE_POINT_MERGE]

Occlusion profiles store only the change points of a piecewise-constant map over half-open intervals. The value at a coordinate is the maximum active rank, with `None` as bottom. The caller chooses an ordered rank, such as `(priority, source_id)` for deterministic identity on ties. The sweep then operates on the chosen order.

```rust
use std::ops::Range;

use itertools::{EitherOrBoth, Itertools};

pub struct Span {
    start: i64,
    end: i64,
}

impl Span {
    pub fn new(Range { start, end }: Range<i64>) -> Option<Self> {
        (start < end).then_some(Self { start, end })
    }
}

pub struct Profile<R>(Vec<(i64, Option<R>)>);

impl<R: Copy + Ord> Profile<R> {
    pub fn span(Span { start, end }: Span, rank: R) -> Self {
        Self(vec![(start, Some(rank)), (end, None)])
    }

    pub fn overlay(self, other: Self) -> Self {
        use EitherOrBoth::{Both, Left, Right};

        Self(
            self.0
                .into_iter()
                .merge_join_by(other.0, |a, b| a.0.cmp(&b.0))
                .scan((None, None), |active, event| {
                    let (x, a, b) = match (*active, event) {
                        ((_, b), Left((x, a))) => (x, a, b),
                        ((a, _), Right((x, b))) => (x, a, b),
                        (_, Both((x, a), (_, b))) => (x, a, b),
                    };
                    *active = (a, b);
                    Some((x, a.max(b)))
                })
                .dedup_by_key(|&(_, rank)| rank)
                .collect(),
        )
    }

    pub fn visible<'p>(
        &'p self, viewport: &Span,
    ) -> impl Iterator<Item = (Range<i64>, R)> + use<'p, R> {
        let Span { start, end } = *viewport;
        self.0[self.0.partition_point(|&(x, _)| x <= start).saturating_sub(1)..]
            .array_windows()
            .take_while(move |[(x, _), _]| *x < end)
            .filter_map(move |[(x, rank), (y, _)]| {
                rank.map(|rank| (start.max(*x)..end.min(*y), rank))
            })
    }
}
```

`EitherOrBoth` distinguishes an absent event from an event that clears an operand's current rank. At a shared coordinate, `Both` applies both changes before emitting the maximum. Consecutive deduplication keeps the first knot of each constant run. Each input already summarizes its active layers, so the scanner retains one active rank per operand.

For `A = 0..8`, `B = 2..6` and `C = 6..10` with `A < B < C`, the canonical knots are `0:A, 2:B, 6:C, 10:None`. B's end and C's start coincide. Exposing the left event first could invent a spurious reappearance of A. The endpoint at 8 disappears. A query for `4..9` returns `4..6:B` and `6..9:C`. A nonempty `Span` establishes endpoint order at construction for both an input segment and a viewport. Binary search starts at the predecessor, so every available window ends after the viewport starts. The scan stops before any window starting at or beyond the viewport end. Since both ranges are nonempty, each span the scan reaches has a positive overlap. The remaining filter recognizes uncovered intervals. Setup is logarithmic in the knot count and the scan looks at most one window beyond the intersecting ones. The closing knot completes the final window with no flush state. `use<'p, R>` lets the viewport die once its endpoints are copied.

Merging costs `O(m + n)` in input knots. A left fold over singleton profiles can be quadratic. Balanced merging costs at most `O(n log n)` for `n` initial spans because a level can only retain or discard input event coordinates. Pointwise maximum forms a join-semilattice. A left-biased tie rule can preserve associativity while making operand order observable. Worker-local source numbers can change the rank itself.

Keeping the winning rank suffices for subsequent maximum overlays. Arbitrary layer deletion needs suppressed contenders, and partial transparency needs a composition law over richer values. A sorted endpoint sweep with an active multiset can retain the information needed by deletions in a flat batch.

[Itertools 0.16 · merge join](https://docs.rs/itertools/0.16.0/itertools/trait.Itertools.html#method.merge_join_by) · [Consecutive deduplication](https://docs.rs/itertools/0.16.0/itertools/trait.Itertools.html#method.dedup_by_key) · [Slice partitioning](https://doc.rust-lang.org/std/primitive.slice.html#method.partition_point) · [Precise capturing](https://doc.rust-lang.org/reference/types/impl-trait.html#precise-capturing)

## [09]-[OPAQUE_TYPES]

Return-position opaque types derive their identity from their declaration and captured generic arguments. Each instantiation has one hidden type, so branches returning distinct adapter or closure types need a common concrete representation. A return-position opaque type in a trait (RPITIT) is an anonymous associated return type chosen by each implementation. Stable generic consumers can use its declared bounds. Named associated types give them a projection for additional bounds. A hand-written future or erased pointer supplies a nameable stable implementation when a native future type cannot be named. Nightly `impl_trait_in_assoc_type` lets the associated definition itself be opaque. [Opaque types and RPITIT](https://doc.rust-lang.org/reference/types/impl-trait.html), [opaque associated type tracking](https://github.com/rust-lang/rust/issues/63063).

| [INDEX] | [INTERFACE]                                                 | [CONSEQUENCE]                                              |
| :-----: | :---------------------------------------------------------- | :--------------------------------------------------------- |
|  [01]   | `fn run(&self) -> impl Iterator<Item = Item>`               | Hide the adapter behind the declared capabilities          |
|  [02]   | `type Iter<'a>: Iterator where Self: 'a`                    | Let consumers project and constrain `T::Iter<'a>`          |
|  [03]   | `type Iter<'a> = impl Iterator<Item = Item> where Self: 'a` | Name the family in the trait and hide the type in the impl |
|  [04]   | `type Saved = impl Trait` with `#[define_opaque(Saved)]`    | Share one hidden type across defining items                |
|  [05]   | `impl Trait + use<'store, T>`                               | Limit capture to named generic parameters                  |
|  [06]   | `impl Trait + 'store`                                       | Require the hidden type to outlive `'store`                |
|  [07]   | `Pin<Box<dyn Future<Output = R> + Send + 'a>>`              | Erase a lifetime-dependent future with virtual polling     |

Opaque associated definitions and reusable opaque aliases require feature gates. Each independent return-position `impl Trait` has its own identity. Precise capture lists must include all type and const parameters in scope, which can require naming an argument-position `impl Trait` parameter. In edition 2024 an outlives bound alone still permits the capture of unrelated lifetimes. The boxed future works on stable Rust and carries the cost of boxing and dynamic dispatch.

Borrowed callbacks that suspend have a family of call futures. With `impl for<'a> AsyncFnMut(&'a mut [u8])`, the returned future can borrow both the argument and the callable, and the next exclusive call must wait until the earlier future releases its borrow. With `impl for<'a> FnMut(&'a mut [u8]) -> F`, `F` is chosen outside the binder. It cannot express a different future type as a function of each argument borrow. A closure returning an async block can clone a handle into an independent owned future, while an async closure can lend its captured state. `move` describes how captures enter the closure. The capture’s use determines whether an ordinary closure implements `Fn`, `FnMut`, or only `FnOnce`. Its owned references can still borrow external storage. [Async closures and call families](https://blog.rust-lang.org/2025/02/20/Rust-1.85.0/), [closure types and async lending](https://doc.rust-lang.org/reference/types/closure.html).

Even with a `Send` receiver, a method's future can retain thread-local state. Nightly `return_type_notation` lets a consumer of `S: PageSource` add `S::read(..): Send` to constrain that particular hidden return. Spawning also needs the future's output to meet the runtime's bounds. A stable trait can promise `fn read(&self, …) -> impl Future<Output = Page> + Send` when every implementation can meet the stronger contract. Copying a key or cloning a handle before creating the future can remove the receiver borrow from the future. [Return type notation](https://github.com/rust-lang/rust/issues/109417) · [Tokio spawn bounds](https://docs.rs/tokio/latest/tokio/task/fn.spawn.html)

## [10]-[SUSPENSION_AND_CANCELLATION]

Reserve channel capacity before moving a pending batch. The caller owns the buffer during the wait. A successful reservation and a synchronous move into the permit establish the transfer in the same poll.

```rust
use std::mem::take;

use tokio::sync::mpsc::error::SendError;
use tokio::sync::mpsc::Sender;

async fn enqueue<T>(sender: &Sender<Vec<T>>, batch: &mut Vec<T>) -> Result<(), SendError<()>> {
    sender.reserve().await?.send(take(batch));
    Ok(())
}
```

Reservation failure leaves the batch with the caller. Cancellation while waiting also preserves its contents, though it loses the reservation's queue position. `take` moves the vector, including its backing allocation, into the channel and leaves a fresh empty vector. A producer that needs to reuse capacity can exchange buffers with the consumer. This protocol treats a submitted empty batch as a message. A producer that treats an empty batch as no work can retain a nonempty batch type at the source. A borrowed permit needs no sender clone. An owned permit can move between independently owned tasks and returns its sender on `send`. Processing acknowledgment is a separate receiver operation, which can remain outstanding after the sender stops waiting. [Borrowed reservation](https://docs.rs/tokio/latest/tokio/sync/mpsc/struct.Sender.html#method.reserve) · [Owned permit](https://docs.rs/tokio/latest/tokio/sync/mpsc/struct.OwnedPermit.html)

Before its first poll, a future already owns its captures. At suspension it retains the child future and locals needed for resumption or destruction. To keep a `!Send` guard out of a suspended state, take the guard in a block and return the snapshot from that block before awaiting. A `match` on a guard-producing expression can retain the guard through the chosen arm. When a later write depends on the same logical record, carry its generation in the snapshot and decide whether to write under the new guard. [Edition 2024 temporary scopes](https://doc.rust-lang.org/edition-guide/rust-2024/temporary-tail-expr-scope.html) · [If-let scope](https://doc.rust-lang.org/edition-guide/rust-2024/temporary-if-let-scope.html) · [Destructors](https://doc.rust-lang.org/reference/destructors.html)

MIR drop elaboration destroys initialized projected places, including along unwind edges. A user destructor can inspect its entire value, so moving a field directly out of a type with `Drop` is restricted. `Option::take` transfers a resource while leaving a valid empty field for the parent destructor. Safe forgetting means a guard can release a resource on drop but cannot require clients to finish a transaction. [MIR drop elaboration](https://rustc-dev-guide.rust-lang.org/mir/drop-elaboration.html), [drop check](https://doc.rust-lang.org/nomicon/dropck.html), [forget](https://doc.rust-lang.org/std/mem/fn.forget.html).

Order resources by dependency. Local bindings drop in reverse declaration order, while struct fields drop in declaration order after the owner's `Drop` body. Give final commit, flush or close an explicit result-bearing operation. Consume the resource when completion takes away its previous capabilities. A publish operation can finish a staged file, then `NamedTempFile::persist` the replacement on the same filesystem. Its error returns the staging owner for a retry or cleanup. Atomic replacement of the name and recovery after power loss are separate guarantees. File synchronization and directory persistence follow the destination filesystem's contract. Destructors supply fallback cleanup on normal scope exit and unwinding. [Drop scopes](https://doc.rust-lang.org/reference/destructors.html#drop-scopes) · [Persisting a staged file](https://docs.rs/tempfile/latest/tempfile/struct.NamedTempFile.html#method.persist)

Pinning commits an address-sensitive pointee to its location until destruction. The drop guarantee also forbids reusing its storage before destruction, even when the underlying bytes can be accessed by unsafe code. Structural pin projection decides which fields inherit that contract. For a wrapper containing an active child future and a movable metadata buffer, a projection can give `Pin<&mut Child>` for polling and `&mut Buffer` for replacement. Once the child is structurally pinned, the wrapper's `Unpin` behavior and destructor must honor that projection. `Pin<Box<F>>` owns the allocation and `Pin<&mut F>` borrows pinned storage. Either handle can move while retaining the same pointee. Choosing `F = dyn Future<Output = T>` independently erases the concrete future. [Pin contract, drop guarantee and structural projection](https://doc.rust-lang.org/std/pin/#projections-and-structural-pinning)

Require `Unpin` only when the operation needs ordinary mutable access to the pinned value. A driver can take any `F: Future`, pin it locally with `pin!` and pass `future.as_mut()` to successive waits. A timeout then releases its borrow and the next wait resumes the same operation. Stop after `Ready`. A child future can panic on a second poll after completion. [Local pinning](https://doc.rust-lang.org/std/pin/macro.pin.html) · [Timeout ownership](https://docs.rs/tokio/latest/tokio/time/fn.timeout.html)

Wrappers that delegate polling can pass the current context directly to their children. A future that owns readiness must arrange a wakeup before returning `Pending`. Register the current waker before the decisive readiness read so a concurrent publication cannot fall between that read and registration. A wake schedules another poll. The operation still needs to read its result, and repeated wakes can coalesce. [Future polling](https://doc.rust-lang.org/std/future/trait.Future.html#tymethod.poll) · [AtomicWaker](https://docs.rs/futures/latest/futures/task/struct.AtomicWaker.html)

Tower readiness can reserve capacity for a particular service instance. Move the ready instance into the future or call it before wrapping its returned future. A clone can represent an instance without that reservation. [Tower readiness and cloning](https://docs.rs/tower-service/latest/tower_service/trait.Service.html#be-careful-when-cloning-inner-services)

Choose the suspension interface by what its caller exchanges with it. A nightly `gen` block packages a lazy producer as an iterator. A `Future` may suspend and wake its caller before completing once. Nightly `AsyncIterator` yields successive values with a wakeup protocol. Nightly `Coroutine<R>` can receive an argument at each resumption and return a final result distinct from its yields. Nightly `AsyncDrop` explores suspended destruction. Keep recoverable close failures and retry in an explicit completion operation that returns a result. [Generator blocks](https://doc.rust-lang.org/nightly/unstable-book/language-features/gen-blocks.html) · [Async iteration](https://doc.rust-lang.org/nightly/std/async_iter/trait.AsyncIterator.html) · [Coroutine protocol](https://doc.rust-lang.org/nightly/std/ops/trait.Coroutine.html) · [AsyncDrop](https://doc.rust-lang.org/nightly/std/future/trait.AsyncDrop.html)

## [11]-[COHERENCE_AND_SOLVERS]

Trait arguments select possible implementations and associated projections describe their results. In `write`, the solver normalizes `<(Format, (File, ())) as Pluck<File, There<Here>>>::Rest` by selecting the tail impl first. Its obligation for `(File, ())` selects the head impl and returns `()`, leaving `(Format, ())`. A bound `Decode<Format, Record = T>` equates a projection, while `Decode<Format, Record: Display>` asks for a capability of the projected type. [Associated types and bounds](https://doc.rust-lang.org/reference/items/associated-items.html#associated-types).

Generic bodies rely on assumptions from the parameter environment. A projection can remain abstract until instantiation. The next solver uses `NormalizesTo` to seek an underlying term and `AliasRelate` when equality depends on normalization. Projections with different arguments can agree when a blanket impl selects the same output for both. Comparing only projection arguments would miss the equality and potential overlap. [Normalization and alias equality](https://rustc-dev-guide.rust-lang.org/normalization.html) · [Next-solver changes](https://rustc-dev-guide.rust-lang.org/solve/significant-changes.html)

Canonicalization replaces caller-local inference variables with canonical variables carrying universe information so queries can be reused. A `for<'a>` goal introduces a rigid placeholder in a new universe. Solving outer `R` in `scope` cannot use the inner brand. Well-formed reference types can imply outlives bounds. Coinduction can prove recursive `Send` goals, while `type Output = <Self as Trait>::Output` supplies no term for normalization. [Canonicalization](https://rustc-dev-guide.rust-lang.org/solve/canonicalization.html) · [Coinduction and productive cycles](https://rustc-dev-guide.rust-lang.org/solve/coinduction.html) · [Implied bounds](https://doc.rust-lang.org/reference/trait-bounds.html#implied-bounds)

Rust applies the orphan rule by scanning `Self` and trait arguments in order. A foreign trait with a local type late in the argument list can reject an uncovered parameter appearing before that local type. A fundamental wrapper such as `Box<Local>` can respect locality of the wrapped type, yet `Box<T>` leaves `T` uncovered. A blanket implementation of a local extension trait over all iterators rules out conflicting implementations for covered special cases. A newtype confines the behavior to an explicit adapter. A negative impl is a compatibility commitment. Absence of a positive impl can still leave another crate free to add one. Nightly `min_specialization` permits constrained forms of compiler-selected overlap. A runtime predicate remains part of the selected implementation's execution. [Coherence and orphan rules](https://doc.rust-lang.org/reference/items/implementations.html#trait-implementation-coherence), [negative impls](https://github.com/rust-lang/rust/issues/68318), [specialization](https://github.com/rust-lang/rust/issues/31844).

Stable free type aliases expand to their right-hand sides. Writing `type Owned<T: Clone> = Box<T>` does not turn the alias into a proof of `T: Clone` at its use sites. A wrapper or an operation can declare the invariant at a boundary where Rust enforces it. Nightly `checked_type_aliases` experiments with checking declaration well-formedness, enforcing bounds at alias uses and changing the privacy rules. An inherent associated type would let a family belong to its concrete receiver type, while a trait-associated family establishes projection through a selected impl. `associated_type_defaults` experiments with defaulting that projection in trait declarations. Inside a generic trait method a default that implementations can override provides weaker equality evidence than a declared bound. [Checked type aliases](https://github.com/rust-lang/rust/issues/112792) · [Inherent associated types](https://github.com/rust-lang/rust/issues/8995) · [Associated type defaults](https://github.com/rust-lang/rust/issues/29661)

### [11.1]-[LOWERING_STAGES]

| [INDEX] | [STAGE]                                     | [WHAT_TO_INSPECT]                                                |
| :-----: | :------------------------------------------ | :--------------------------------------------------------------- |
|  [01]   | Macro expansion · `-Zunpretty=expanded`     | Generated declarations, implementation heads and expansion order |
|  [02]   | HIR and THIR construction                   | Resolved names, inferred types and adjustments in typed bodies   |
|  [03]   | MIR borrow checking · `-Zdump-mir=<filter>` | Control flow, projected places, loans, moves and liveness        |
|  [04]   | Trait solving · `-Znext-solver=globally`    | Selection of the next solver for bodies and coherence            |
|  [05]   | MIR transformation and interpretation       | Drop elaboration, coroutine storage and constant evaluation      |
|  [06]   | Monomorphization · `-Zprint-mono-items`     | Reachable concrete instances collected for code generation       |
|  [07]   | Backend · `--emit=llvm-ir`                  | Optimized code for one instantiation and target                  |

Expanded text loses the syntax contexts used by hygiene. Exhaustiveness, unsafety and explicit tail-call checking use THIR. Select experimental loan reasoning with `-Zpolonius=next`. For higher-ranked assumptions, `-Zassumptions-on-binders` implies the global solver and includes `min_coroutines` and `constraints` modes.

Drop elaboration tracks initialization. Coroutine transformation generates storage and drop paths for each state. Constant evaluation interprets MIR for required constants. One generic item can produce many concrete instances. Debug format, target features and LTO can change the resulting backend code.

rustc organizes these operations as queries. A red–green incremental dependency graph can reuse a result when its inputs stay green, or when recomputation produces the same fingerprint. Downstream work therefore follows query dependencies and results. A change in a public generic implementation can still require code generation in another crate that instantiates it. [Compiler overview](https://rustc-dev-guide.rust-lang.org/overview.html) · [THIR](https://rustc-dev-guide.rust-lang.org/thir.html) · [Monomorphization collection](https://rustc-dev-guide.rust-lang.org/backend/monomorph.html) · [Red–green queries](https://rustc-dev-guide.rust-lang.org/queries/incremental-compilation.html)

`values.push(values.len())` reserves a mutable receiver loan, reads length, then activates exclusivity at the call. `Vec::push(&mut values, values.len())` creates an explicit mutable reference while evaluating the first argument and is rejected. The distinction comes from the receiver adjustment's reservation and activation. Non-lexical regions follow MIR control flow, so last use can end a borrow while the borrowed owner's destruction remains scheduled. [Two-phase borrows](https://rustc-dev-guide.rust-lang.org/borrow-check/two_phase_borrows.html) · [MIR borrow checking](https://rustc-dev-guide.rust-lang.org/borrow_check.html)

## [12]-[CAPTURE_AND_REBORROWING]

### [12.1]-[CAPTURE_MODES]

Capture paths designate places and can stop at an ancestor. The capture mode determines how the environment obtains it. The call trait follows from what the body does with the environment. These decisions are independent enough that a `move` closure can still implement `Fn`, and a closure with no `move` can be `FnOnce` because the body consumes a captured field.

| [INDEX] | [SPELLING]                                       | [CONTRACT]                                                          |
| :-----: | :----------------------------------------------- | :------------------------------------------------------------------ |
|  [01]   | `move \|x\| state.lookup(x)`                     | Own the captured place and allow repeated shared calls through `Fn` |
|  [02]   | `async move \|row\| sink.write(row).await`       | Let each call future reborrow the async closure                     |
|  [03]   | `for<'a> \|s: &'a str\| -> &'a str { s.trim() }` | Bind each returned borrow to its invocation                         |
|  [04]   | `\|\| move(value)`                               | Select an individual owned capture with `move_expr`                 |
|  [05]   | `x.use` · `use \|x\| …`                          | Use `UseCloned` under `ergonomic_clones`                            |
|  [06]   | `&raw const packed.field`                        | Construct a raw pointer without creating an unaligned reference     |
|  [07]   | `value.match { … }` · `deref!(pattern)`          | Match after the producer or through a supported smart pointer       |

Moving a reference into a closure still ties the environment to its referent. Owning a capture permits moving it out only once. Cloning a reference-counted owner changes the count and extends storage lifetime. With `move |row| async move { … }`, the ordinary closure transfers values into a separate future.

`closure_lifetime_binder` places the universal binder directly on a closure literal. Packed fields can truncate a capture at the containing object. `postfix_match` places the match after a long producer. `deref_patterns` can change which values the pattern borrows or moves.

Unique immutable capture arises when a closure both needs shared access to a binding holding `&mut T` and mutates through it. An ordinary shared borrow of that binding would permit incompatible aliases. A mutable capture would require the binding itself to be mutable. This capture kind has no standalone type spelling. A dereference through a shared reference, a packed aggregate, indexing and an arbitrary `Deref` can change which prefix is captured. `Box` receives special treatment. Disjoint capture also changes when uncaptured siblings are dropped and which fields contribute to `Send`.

### [12.2]-[CAPABILITY_SUPPRESSION]

Use an exclusive-only field when shared queries need the owner but never need its worker state. `SyncView<T>` gives shared access to its contents for `T: Sync` and exclusive access to any `T`. Its `Sync` impl can therefore admit a `!Sync` worker without providing a shared path to it. The worker's `Send` requirements still apply when the owner moves across threads. `SyncView::from_pin_mut` and `as_pin_mut` preserve pinning for the exclusive path.

On nightly, `reborrow` introduces `#[derive(Reborrow)]` for eligible aggregates. A shorter exclusive reborrow disables use of the source for the overlapping lifetime. `#[derive(CoerceShared)]` with `#[coerce_shared(Target)]` describes the shared counterpart, whose target must be `Copy`. The source becomes available again when that loan ends.

In the experimental `sized_hierarchy`, `Sized: MetaSized` and `MetaSized: PointeeSized`. The first provides static size, the second a size derivable from pointer metadata, the third permits a pointee with no available size. A pointer operation that merely transports identity needs less evidence than one constructing a value or a slice.

`move_trait` investigates `T: ?Move`. `forget_trait` explores restrictions on skipping destruction. These experiments leave their final contracts open. Sound stable abstractions must tolerate safe forgetting and use the existing pin contract for address-sensitive values.

Live uses and pending destructors impose different outlives requirements. `unsafe impl<#[may_dangle] T> Drop for …` under `dropck_eyepatch` weakens the requirements for an asserted unused parameter. Owned elements with drop glue can restore transitive obligations. Phantom ownership, variance and destructor access must agree.

[Capture modes](https://doc.rust-lang.org/reference/types/closure.html) · [Explicit binders](https://github.com/rust-lang/rust/issues/97362) · [Move expressions](https://github.com/rust-lang/rust/issues/155050) · [UseCloned](https://doc.rust-lang.org/nightly/std/clone/trait.UseCloned.html) · [SyncView](https://github.com/rust-lang/rust/blob/f80689d74e29de2854c17080202a458e0a690646/library/core/src/sync/sync_view.rs) · [Marker definitions](https://github.com/rust-lang/rust/blob/f80689d74e29de2854c17080202a458e0a690646/library/core/src/marker.rs) · [Drop checking](https://doc.rust-lang.org/nomicon/phantom-data.html)

## [13]-[PROVENANCE_AND_LAYOUT]

Representation restrictions become contracts at the boundary between initialized values and storage. Size, alignment, validity, niche availability, calling convention and allocation ownership answer different questions.

| [INDEX] | [REPRESENTATION]                       | [CONSEQUENCE]                                                      |
| :-----: | :------------------------------------- | :----------------------------------------------------------------- |
|  [01]   | `Option<NonZeroU32>`                   | Use zero for absence under the documented niche guarantee          |
|  [02]   | `#[repr(transparent)]`                 | Give an eligible wrapper the layout and ABI of its principal field |
|  [03]   | `#[repr(C)]`                           | Select C layout rules for the marked aggregate                     |
|  [04]   | `#[repr(packed)]` · `&raw const field` | Take a raw borrow of a potentially unaligned field                 |
|  [05]   | `UnsafeCell<T>`                        | Permit mutation through shared access to the cell                  |
|  [06]   | `NonNull<T>`                           | Carry a non-null covariant pointer                                 |

`MaybeUninit<NonZeroU32>` admits other memory states, so an enclosing `Option` loses the original niche guarantee. Transparent layout alone gives no general niche guarantee for enclosing types. Nested fields retain their own representations under `repr(C)` and padding can remain uninitialized. Forming a reference before an unaligned read already requires alignment.

`UnsafeCell` preserves the exclusivity of exclusive references, and concurrent access still requires synchronization. Wrappers exposing writes through `NonNull` must account for variance and borrowing in their interface.

`UnsafeCell<T>` preserves `T`'s layout while it changes aliasing permissions and can lose an outer niche. Substituting `UnsafeCell<NonNull<T>>` for `NonNull<T>` inside a larger type is therefore a different operation from substituting at the outer boundary. `repr(C)` also does not initialize padding or stabilize a native Rust field's layout. Decode bytes into eligible values before constructing references to typed fields. [Type layout](https://doc.rust-lang.org/reference/type-layout.html) · [Option representation](https://doc.rust-lang.org/std/option/#representation) · [UnsafeCell memory layout](https://doc.rust-lang.org/std/cell/struct.UnsafeCell.html#memory-layout) · [NonNull variance](https://doc.rust-lang.org/std/ptr/struct.NonNull.html)

Pointer addresses and allocation provenance participate in different operations. A tagged node pointer can clear the tag with `map_addr` and preserve its provenance. Reconstructing the same number from arbitrary bytes supplies no allocation authority. Arrays in distinct allocations can have adjacent addresses. Even then, a pointer into one cannot justify a typed slice spanning both. When deriving disjoint references, allocation extent, alignment, initialization and overlapping use each need their own justification. A safe split from a single valid slice establishes the non-overlap through its partition of the input loan. [Strict provenance](https://doc.rust-lang.org/std/ptr/index.html#strict-provenance) · [Raw slice construction](https://doc.rust-lang.org/std/slice/fn.from_raw_parts.html) · [Undefined behavior](https://doc.rust-lang.org/reference/behavior-considered-undefined.html)

Under nightly `array_try_map`, `[first, second].try_map(std::fs::File::open)` owns each initialized file until the full array succeeds. Failure opening the second drops the first. An in-place decoder using `Vec::spare_capacity_mut` has to represent that prefix ownership itself. Its guard destroys initialized `MaybeUninit<T>` slots on failure, and a successful `set_len` transfers their drop obligations to the vector. A length advanced too early makes drop glue visit uninitialized memory. A length advanced too late without the guard leaks the prefix on unwind. Nightly `TrustedLen` supplies a length obligation for unchecked writes that safe `ExactSizeIterator` cannot establish. [Vec spare capacity](https://doc.rust-lang.org/std/vec/struct.Vec.html#method.spare_capacity_mut) · [MaybeUninit initialization invariants](https://doc.rust-lang.org/std/mem/union.MaybeUninit.html#initialization-invariant) · [TrustedLen](https://doc.rust-lang.org/nightly/std/iter/trait.TrustedLen.html)

Nightly `transmutability` exposes directional evidence through `TransmuteFrom<Source, ASSUMPTIONS>`. A destination can impose stricter validity than its source even when layouts have equal size. Supplying an assumption elects which obligation the caller will uphold, such as alignment of references embedded in the value. An accepted conversion under a particular assumption is conditional evidence. It cannot be transferred to a different source type, a changed representation or differently justified reference. [TransmuteFrom](https://doc.rust-lang.org/nightly/std/mem/trait.TransmuteFrom.html) · [Assumption parameters](https://doc.rust-lang.org/nightly/std/mem/struct.Assume.html)

### [13.1]-[ALLOCATOR_IDENTITY]

Rust 1.100 stabilized `Allocator` and allocator-parameterized owners such as `Vec<T, A>`. The same transition `Vec<T, A>::into_boxed_slice` can remove the mutable length and capacity interface while carrying allocator authority into `Box<[T], A>`. The conversion can discard excess storage, so it does not establish address stability. A borrowed arena allocator can tie allocation lifetime to the owning arena without exposing that owner in each value's element type. For raw parts, preserve a fitting layout and an equivalent allocator when reconstructing ownership. `AllocatorClone` still requires nightly `allocator_ext` and specifies when cloning preserves that equivalence. A successful `grow` or `shrink` transfers the allocation to the returned block, and an error leaves the original live. [Allocator contracts](https://doc.rust-lang.org/std/alloc/trait.Allocator.html) · [AllocatorClone](https://doc.rust-lang.org/nightly/std/alloc/trait.AllocatorClone.html) · [Boxed slice conversion](https://doc.rust-lang.org/std/vec/struct.Vec.html#method.into_boxed_slice)

For an address-sensitive record, allocation, initialization and pinning require a different order. Construct the record at its final address before installing any self-dependent relation. A crate can model the constructor as a fallible in-place initializer, receiving the destination place and owning cleanup of its initialized fields on failure. The Rust for Linux `PinInit<T, E>` contract composes such initializers and only exposes the pinned owner after success. Moving a fully built self-referential value into `Box::pin` would already violate its address dependency. A future can instead establish such a dependency on its first pinned poll. [Rust for Linux pinned initialization](https://rust.docs.kernel.org/pin_init/index.html) · [Pinning address-sensitive types](https://doc.rust-lang.org/std/pin/#pinning-as-a-library-contract)

At a loadable boundary, `extern "C"` selects a function ABI. Rust 2024 `unsafe extern "C"` blocks put responsibility for the declarations on their author. `#[unsafe(export_name = "...")]` selects a symbol and assumes global naming obligations independently of ABI. Values crossing the boundary need compatible representations and a defined allocation owner. `extern "C-unwind"` selects an unwinding ABI. An opaque handle with a consuming release entry point keeps allocator and destructor choices on the originating side. [External blocks](https://doc.rust-lang.org/reference/items/external-blocks.html) · [ABI attributes](https://doc.rust-lang.org/reference/abi.html) · [FFI and unwinding](https://doc.rust-lang.org/nomicon/ffi.html#ffi-and-unwinding)

## [14]-[CONSTANT_EVALUATION]

CTFE interprets MIR in the target's environment, including target integer widths. A `const fn` can also run at runtime. Inline `const { … }` sees enclosing parameters, while nested const items have separate scope. Eligible borrows can promote to static storage. A `const` has no unique address, while one `static` has allocation identity even inside a generic item. [Constant evaluation](https://doc.rust-lang.org/reference/const_eval.html) · [Const blocks](https://doc.rust-lang.org/reference/expressions/block-expr.html#const-blocks) · [Statics and generic scopes](https://doc.rust-lang.org/reference/items/static-items.html#statics--generics)

rustc uses different constant representations for codegen and type checking. A MIR `ConstValue` can represent data emitted through an interpreted allocation. A type-level valtree uses canonical leaves and branching determined by the type, allowing the solver to compare structural values. An address or active union field cannot be inferred from that tree. The fact that a body can be evaluated at compile time therefore establishes neither eligibility as a const parameter type nor symbolic equality of generic arguments. [MIR constants and valtrees](https://rustc-dev-guide.rust-lang.org/mir/index.html#representing-constants) · [CTFE entry points](https://rustc-dev-guide.rust-lang.org/const-eval.html)

### [14.1]-[LAYOUT_DERIVATION]

Both packed formats declare each field's exclusive upper bit index, counted from the least-significant bit. Each next field begins at its predecessor's endpoint. One sequence therefore determines all bit ranges and the result cardinality. The fixed-size entry point illustrates incomplete nightly features. The runtime decoder needs only an ordinary enum and an iterator.

```rust
#![feature(min_adt_const_params, generic_const_items, gca_min_const_items, gca_const_items)]

use core::gca;
use core::marker::ConstParamTy;

#[derive(Clone, Copy, PartialEq, Eq, ConstParamTy)]
pub enum Layout {
    Normal,
    Motion,
}

#[derive(Clone, Copy)]
enum Sign {
    Signed,
    Unsigned,
}

pub enum Value {
    Signed(i32),
    Unsigned(u32),
}

impl Layout {
    const fn fields(self) -> &'static [(u32, Sign)] {
        use Sign::{Signed, Unsigned};
        match self {
            Self::Normal => &[(10, Signed), (20, Signed), (30, Signed), (32, Unsigned)],
            Self::Motion => &[(12, Signed), (24, Signed), (32, Unsigned)],
        }
    }
}

const FIELD_COUNT<const L: Layout>: usize = L.fields().len();

fn read(word: u32, start: u32, (end, sign): (u32, Sign)) -> Value {
    let aligned = word << (u32::BITS - end);
    let shift = u32::BITS - (end - start);
    match sign {
        Sign::Signed => Value::Signed((aligned as i32) >> shift),
        Sign::Unsigned => Value::Unsigned(aligned >> shift),
    }
}

pub fn decode(word: u32, layout: Layout) -> impl Iterator<Item = Value> {
    let fields = layout.fields();
    let starts = core::iter::once(0).chain(fields.iter().map(|&(end, _)| end));
    starts
        .zip(fields.iter().copied())
        .map(move |(start, field)| read(word, start, field))
}

pub fn decode_fixed<const L: Layout>(word: u32) -> [Value; gca!(FIELD_COUNT::<L>)] {
    let fields = const { L.fields() };
    core::array::from_fn(|index| {
        let start = fields[..index].last().map_or(0, |&(end, _)| end);
        read(word, start, fields[index])
    })
}
```

Strictly increasing endpoints through bit 32 define contiguous nonempty fields. The left shift moves the field's highest bit to bit 31, and arithmetic right shift extends its sign. The runtime cursor pairs each field with the preceding endpoint, starting at zero. The fixed entry derives array length from the same table. `from_fn` supplies only indices in that shape, and the selected layout is already a constant. For `Motion`, the word `0x12_7FF_FFF` yields `Signed(-1)`, `Signed(2047)`, `Unsigned(18)`. A runtime boundary can return an enum when both fixed array shapes remain meaningful to the caller.

Here `decode_fixed` uses `-Znext-solver=globally`. The const item body computes the count, and the argument `gca!(FIELD_COUNT::<L>)` supplies the symbolic name to the type system. Instantiation can let the backend inline the one selected field table and unroll the decoder. Reachable layout instantiations can each generate code. Keep the value-level `decode` entry for cases that share one implementation or choose a new layout per word. Further const parameters multiply the possible instances even when only one parameter changes the result type. [Structural const parameter tracking](https://github.com/rust-lang/rust/issues/154042) · [Generic const arguments](https://blog.rust-lang.org/inside-rust/2026/10/02/generic-const-args-and-you/) · [Mono-item collection](https://rustc-dev-guide.rust-lang.org/backend/monomorph.html)

`ConstParamTy` and `min_adt_const_params` govern eligibility of an ADT as a parameter. The derive requires fields at least as visible as their struct, so a structurally admissible public type cannot hide a field through that derive. A closed policy enum can encode admissible combinations as variants, or a private const parameter can stay behind a public operation. Constructing an eligible ADT with a generic constituent such as `gca!(Window { width: N, overlap: true })` requires `gca_adts` in addition to the minimal const-argument gates. The symbolic expression subset accepts eligible constructors and paths. `gca!(N + 1)` exceeds that grammar. Define `const NEXT<const N: usize>: usize = N + 1` under `generic_const_items` and `gca_const_items`, then pass `gca!(NEXT::<N>)`. Distinct opaque const item bodies can fail to unify before concrete evaluation even when they later produce the same number. Defining a transparent item with a `gca!` right-hand side instead exposes its symbolic term. [Generic ADT arguments](https://github.com/rust-lang/rust/issues/163420) · [Const generics project design](https://blog.rust-lang.org/inside-rust/2026/10/02/generic-const-args-and-you/)

Associated const equality combines structural staging with dynamic dispatch. The example uses `-Znext-solver=globally` and both declared gates.

```rust
#![feature(gca_min_const_items, gca_const_items)]

use core::gca;

pub trait Tile {
    const WIDTH: usize;

    fn bytes(&self) -> [u8; gca!(Self::WIDTH)];
}

pub fn blend<const WIDTH: usize>(tiles: [&dyn Tile<WIDTH = { WIDTH }>; 2]) -> [u8; WIDTH] {
    let [left, right] = tiles.map(|tile| tile.bytes());
    core::array::from_fn(|index| left[index].midpoint(right[index]))
}
```

Different tile implementations can enter the same blend once their widths agree. The associated const equality preserves each indirect call’s array shape and makes a length mismatch unrepresentable. Stable `Tile<const WIDTH: usize>` permits one concrete type to implement different widths, whereas the associated value follows the selected implementation. `gca_const_items` remains incomplete and works with `gca_min_const_items`. [Associated const equality and full const item experiment](https://github.com/rust-lang/rust/issues/151972), [minimal const item experiment](https://github.com/rust-lang/rust/issues/132980).

| [INDEX] | [STAGE]              | [MECHANISM]                                                   | [BOUNDARY]                                  |
| :-----: | :------------------- | :------------------------------------------------------------ | :------------------------------------------ |
|  [01]   | Structural parameter | `min_adt_const_params`, `ConstParamTy`                        | Permit a parameter type                     |
|  [02]   | Symbolic constructor | `gca_adts` with `gca!(Ctor { field: N })`                     | Match the constructor and its arguments     |
|  [03]   | Transparent item     | `gca_min_const_items`                                         | Expose the symbolic right-hand side         |
|  [04]   | Opaque item          | `gca_const_items`, `gca_min_const_items`, next solver         | Defer full evaluation until instantiation   |
|  [05]   | Implicit insertion   | `gca_macroless_args`, `gca_macroless_items`                   | Omit explicit `gca!` syntax                 |
|  [06]   | Generic expression   | `generic_const_exprs`                                         | Admit expressions such as `[T; N + 1]`      |
|  [07]   | Const trait call     | `const_trait_impl`, `impl const Trait for T`, `[const] Trait` | Constrain calls during const evaluation     |
|  [08]   | Const propagation    | `const_try`                                                   | Propagate residuals during const evaluation |

Parameter eligibility and the permitted expressions that construct a value are separate decisions. Transparent items define the right-hand side with `gca!(...)`. A generic free const item also needs `generic_const_items`. Opaque evaluation can fail after monomorphization. Implicit insertion leaves the symbolic grammar unchanged. The incomplete `generic_const_exprs` implementation uses different machinery and well-formedness obligations.

Conditional constness constrains trait calls independently of const argument equality. Every operation behind `?` must support const evaluation for the selected context.

## [15]-[FIELD_WITNESSES]

Exclusive ownership lets a decoder change a packet’s representation while preserving its routing sequence. Add `type_changing_struct_update` to the decoder's gates.

```rust
struct Packet<T> {
    sequence: u64,
    body: T,
}

impl Packet<u32> {
    fn unpack<const L: Layout>(self) -> Packet<[Value; gca!(FIELD_COUNT::<L>)]> {
        Packet {
            body: decode_fixed::<L>(self.body),
            ..self
        }
    }
}
```

Here `body` changes type. Omitting `sequence` moves the same field into the new phase. The fixed packet carries the decoded payload, so the transition needs no separate Boolean or marker for successful decoding. Expose a constructor for each legitimate entry phase and provide operations only on the phases that admit them. A fallible transition can borrow its source until success or return the surviving owner in its error so the caller can retry. A caller storing both phases needs a sum type only while both remain possible. Distinct phase parameters can increase monomorphization when methods use them. Share work whose code and bounds are independent of the phase.

Methods taking `&self` borrow the whole receiver. An inferred closure capture or a function taking `&frame.bytes` can leave `frame.scratch` available. Nightly `view_types` experiments with keeping the base type in the projected borrow. For a struct `Frame` with `bytes` and `scratch`, `&view_projection!(frame.{ bytes })` expresses a view of the original type with access to `bytes` only. Prefer a concrete borrow of disjoint fields when callers need a supported capability today. [Field view implementation](https://github.com/rust-lang/rust/blob/f80689d74e29de2854c17080202a458e0a690646/library/core/src/view.rs) · [View type tracking](https://github.com/rust-lang/rust/issues/155938)

Nightly `field_projections` makes a field a type-level witness as in `std::field::field_of!(Frame, bytes)`. An operation generic over `F: Field<Base = Frame>` can project `F::Type` and `F::OFFSET` from the same field identity. This can express a field-directed operation or lens family while retaining the base type. Forming a reference additionally needs alignment, valid storage and permission to borrow the projection. An offset computed for one layout is unsuitable as a persistent wire field identifier. [Field witnesses and supported grammar](https://doc.rust-lang.org/nightly/std/field/macro.field_of.html) · [Field trait](https://doc.rust-lang.org/nightly/std/field/trait.Field.html) · [Field projection tracking](https://github.com/rust-lang/rust/issues/145383)

`type Register = std::pat::pattern_type!(u8 is 0..=31);` describes an experimental restricted scalar type. `accepted @ 0..=31` in a match over ordinary `u8` still binds `accepted` as `u8`. The range guides elimination. An operation accepting `Register` needs a value constructed with the restricted type. The wrapper uses `pattern_types`, and `generic_pattern_types` explores bounds that are generic constants. [Pattern type implementation](https://github.com/rust-lang/rust/blob/f80689d74e29de2854c17080202a458e0a690646/library/core/src/pat.rs) · [Pattern type tracking](https://github.com/rust-lang/rust/issues/123646) · [Generic pattern types](https://doc.rust-lang.org/nightly/unstable-book/language-features/generic-pattern-types.html)

### [15.1]-[TYPE_CHANGING_UPDATES]

| [INDEX] | [FORM]                                        | [FEATURE]                     | [EFFECT]                                  |
| :-----: | :-------------------------------------------- | :---------------------------- | :---------------------------------------- |
|  [01]   | `pub mut(self) field: T`                      | `mut_restriction`             | Expose reads and restrict direct writes   |
|  [02]   | `pub impl(crate) trait T`                     | `impl_restriction`            | Expose bounds and reserve implementations |
|  [03]   | `Stage { output: transform(input), ..stage }` | `type_changing_struct_update` | Preserve compatible omitted fields        |
|  [04]   | `Setting { required, .. }`                    | `default_field_values`        | Use declared const defaults               |
|  [05]   | `unsafe` fields                               | `unsafe_fields`               | Require callers to uphold an invariant    |
|  [06]   | `reuse`                                       | `fn_delegation`               | Forward an implementation                 |

[Visibility restrictions](https://github.com/rust-lang/rust/issues/105077) on direct writes leave interior mutability available through the field's API. [Type-changing updates](https://github.com/rust-lang/rust/issues/86555) require explicit values for fields whose types change. [Field defaults](https://github.com/rust-lang/rust/issues/132162) work independently of `Default`.

[Unsafe fields](https://rust-lang.github.io/rfcs/3458-unsafe-fields.html) place an obligation on selected field operations to preserve an aggregate invariant. With [delegation](https://github.com/rust-lang/rust/issues/118212), receiver adaptations must preserve the delegate's resource and lifetime contracts.

## [16]-[ATTRIBUTES_AND_REFLECTION]

### [16.1]-[DECLARATIVE_ATTRIBUTES]

Declarative `attr` rules match attribute arguments and an item, then replace the item. A `derive()` rule appends items. Here one attribute declares the runtime choices and generates the selector for a generic correlation kernel.

```rust
#![feature(macro_attr)]

macro_rules! kernels {
    attr($choice:ident { $($variant:ident = $width:literal),+ })
    (fn $kernel:ident<const $n:ident: usize>($x:ident: $ty:ty) -> $out:ty $body:block) => {
        fn $kernel<const $n: usize>($x: $ty) -> $out $body

        enum $choice { $($variant),+ }

        impl $choice {
            fn kernel(self) -> fn($ty) -> $out {
                match self { $(Self::$variant => $kernel::<$width>),+ }
            }
        }
    };
}

#[kernels(Block { Narrow = 4, Wide = 16 })]
fn correlation<const N: usize>(terms: &[(i16, i16)]) -> i128 {
    let product = |(x, y): (i16, i16)| i128::from(x) * i128::from(y);
    let (blocks, tail) = terms.as_chunks::<N>();
    blocks
        .iter()
        .flat_map(|block| block.map(product))
        .chain(tail.iter().copied().map(product))
        .sum()
}
```

For an iterator of term slices, `segments.map(block.kernel())` selects once, then applies the pointer to each segment. Variant, specialization and selector arm derive from one repetition. The distinct function items coerce to a common pointer because the signature is independent of `N`. A matched type mentioning `N` would fail outside its binder, and zero is invalid for `as_chunks`. The matcher accepts both syntactically. Exact `i128` accumulation of pairwise `i16` products preserves the result under regrouping on supported targets. `-Zprint-mono-items` exposes the concrete widths. Inspecting `--emit=llvm-ir` for those widths shows whether each block became unrolled or vectorized.

| [INDEX] | [MECHANISM]                                                               | [EXPANSION_BOUNDARY]                                         |
| :-----: | :------------------------------------------------------------------------ | :----------------------------------------------------------- |
|  [01]   | `$e:expr` · `$p:pat_param`                                                | Parse fragments in the macro definition’s edition            |
|  [02]   | `$crate` · mixed-site hygiene                                             | Resolve a path in the defining crate under normal visibility |
|  [03]   | `macro_metavar_expr` · `${count($x)}` · `${index()}`                      | Compute repetition metadata at the selected depth            |
|  [04]   | `macro_metavar_expr_concat` · `${concat(get_, $field)}`                   | Generate an identifier in the expansion                      |
|  [05]   | `macro_derive` · `derive() (struct $n:ident $fields:tt)`                  | Match a specific declaration grammar                         |
|  [06]   | `#[proc_macro_attribute]` · `#[proc_macro_derive(Name, attributes(...))]` | Parse syntax before trait selection and type inference       |
|  [07]   | `#[diagnostic::on_unimplemented]` · `#[diagnostic::do_not_recommend]`     | Explain an obligation or suppress a misleading suggestion    |
|  [08]   | `#[track_caller]`                                                         | Propagate the caller location through direct calls           |
|  [09]   | `#[define_opaque(...)]`                                                   | Mark a defining use of an opaque alias                       |

Forwarded expression fragments are opaque to literal rematching. `tt`, `ident` and `lifetime` have special forwarding rules. Generated identifiers obey ordinary namespace and coherence rules. Matching generics, where clauses and tuple forms requires additional patterns or a richer parser. Derive helper attributes supply inert metadata to a procedural derive.

Diagnostic attributes leave the solver result unchanged. Coercing a function to a pointer introduces a shim and loses caller propagation. Separate opaque declarations retain separate type identities.

`#[macro_export]` makes a macro public at the crate root whatever module declares it. Mixed-site hygiene resolves labels and local variables at the definition and every other name at the invocation. An expansion spelling `::dependency::Type` therefore compiles only in a caller with that dependency, and an unqualified `env!` can meet a macro of that name in the caller. `$crate::build::Build` names the defining crate from every caller, and each segment of the path must be visible there. A re-export (`pub use dependency::Type;`) gives a dependency's type such a path. Cargo sets `CARGO_PKG_NAME` for each crate it compiles, so `::core::env!("CARGO_PKG_NAME")` in the expansion reports the calling package. [Macro scoping and hygiene](https://doc.rust-lang.org/reference/macros-by-example.html#hygiene) · [Cargo environment variables](https://doc.rust-lang.org/cargo/reference/environment-variables.html#environment-variables-cargo-sets-for-crates)

`cfg_select!` emits the first matching token branch during expansion. `#[cfg]` can elide an item and `#[cfg_attr]` can introduce attributes. `cfg!(predicate)` produces a Boolean expression, so both arms of an ordinary `if` still face resolution and type checking. Macro expansion precedes trait solving, while CTFE reflection queries run later on selected types. The phase determines whether a mechanism can introduce declarations, inspect layouts or select over inferred evidence. [Conditional compilation](https://doc.rust-lang.org/reference/conditional-compilation.html) · [cfg_select!](https://doc.rust-lang.org/std/macro.cfg_select.html) · [Attribute safety and expansion order](https://doc.rust-lang.org/reference/attributes.html)

### [16.2]-[COMPILE_TIME_REFLECTION]

Use the declared member as the source of its name, size and position. The inline constant projects a concrete type, variant and field to ordinary values. The runtime operation can then compare occupied byte ranges directly.

```rust
#![feature(type_info)]

use std::any::TypeId;
use std::ops::Range;

fn member<T: 'static, const V: usize, const I: usize>() -> Option<(&'static str, Range<usize>)> {
    let (name, offset, size) = const {
        let field = TypeId::of::<T>().field(V, I);
        (field.name(), field.offset(), field.type_id().size())
    };
    size.map(|n| (name, offset..offset + n))
}
```

For `member::<Packet<u32>, 0, 1>()` the label `body` and a four-byte interval derive from the same `FieldId`. Its offset can precede the first declared field in a Rust-layout struct. An empty interval can share its start address with another field. An explicit size includes padding inside the field and says nothing about initialization of those bytes.

Under `type_info`, `TypeId::info` returns a non-exhaustive `TypeKind`. `variants()` counts constructors and `fields(v)` bounds member indices. A struct has variant zero. An out-of-range index here fails constant evaluation at instantiation. `None` denotes unavailable size information. Variant-specific metadata describes a layout without proving which variant a runtime value inhabits. Renaming a field changes the reflected label. A wire protocol needs its own stable identifiers.

Reflection through `get_impl_fn_ty` can resolve a supported non-generic inherent function by a metadata-provided name. `fn_def_to_fn_ptr` checks its requested pointer type during evaluation. A direct method call can instead use an ordinary compiler-checked path.

`#![register_tool(schema(reflect))]` with `register_tool` and `type_info` opts a tool namespace into `reflected_attrs()`. Raw documentation is available through `docs()`. An attribute string still needs interpretation.

`const { TypeId::of::<T>().trait_info_of::<dyn Trait>() }` requests implementation metadata for a sized source and a supported object type. Vtable metadata supplies neither valid data nor a borrow. Experimental `core::mem::type_info::of` can produce identities without the ordinary `'static` precondition. Feeding those identities into a registry whose soundness depends on that precondition is invalid.

[Attribute grammar · RFC 3697](https://rust-lang.github.io/rfcs/3697-declarative-attribute-macros.html) · [Derive grammar · RFC 3698](https://rust-lang.github.io/rfcs/3698-declarative-derive-macros.html) · [Matcher hygiene](https://doc.rust-lang.org/reference/macros-by-example.html) · [Concatenation](https://doc.rust-lang.org/nightly/unstable-book/language-features/macro-metavar-expr-concat.html) · [Reflection implementation](https://github.com/rust-lang/rust/blob/f80689d74e29de2854c17080202a458e0a690646/library/core/src/mem/type_info.rs) · [Trait metadata](https://github.com/rust-lang/rust/blob/f80689d74e29de2854c17080202a458e0a690646/library/core/src/any.rs#L773-L824)

## [17]-[KERNEL_LOWERING]

### [17.1]-[SHAPE_PRESERVATION]

| [INDEX] | [OPERATION]                                                | [INFORMATION_RETAINED]                                            |
| :-----: | :--------------------------------------------------------- | :---------------------------------------------------------------- |
|  [01]   | `xs.as_chunks::<N>()` · `array_windows::<N>()`             | Disjoint arrays plus remainder or overlapping borrowed arrays     |
|  [02]   | `slice.get_disjoint_mut([i, j, k])`                        | Array of exclusive references with proven bounds and disjointness |
|  [03]   | `slice.select_nth_unstable_by` · `partition_point`         | Selected element or boundary of an existing partition             |
|  [04]   | `Vec::extract_if(range, pred)`                             | Lazy removal with unvisited elements retained on early drop       |
|  [05]   | `NonNull::try_cast_aligned::<U>` · `cast_slice(n)`         | Alignment or element count                                        |
|  [06]   | `Alignment::new(n)` · `Alignment::of_val(x)`               | Nonzero power of 2, including alignment of unsized values         |
|  [07]   | `checked_cast::<D>` · `strict_cast::<D>`                   | Failure through `Option` or guaranteed panic on overflow          |
|  [08]   | `widen::<D>` · `checked_truncate::<D>`                     | Permitted width relation in a trait bound                         |
|  [09]   | `DropGuard::new(value, cleanup)` · `DropGuard::dismiss(g)` | Ownership of the value after dismissal                            |

Chunks and windows retain their width in the type. Both panic for `N = 0`. Pairwise overlap checks in `get_disjoint_mut` can dominate large batches. Selection partitions an unsorted slice without sorting either side. Binary partition search requires the predicate to partition the input already. Equal keys need a tie policy when identity matters. An extraction predicate can mutate retained elements.

Pointer alignment and slice metadata still leave allocation extent, initialization and aliasing to the caller. `Alignment::of_val` accepts dynamically sized values. Under `integer_casts`, `wrapping_cast` and `saturating_cast` deliberately change out-of-range values. `integer_widen_truncate` separates selecting a wider destination from checking a particular value.

`DropGuard` is stable in Rust 1.100. Dismissal returns the inner value and drops closure captures without invoking cleanup. When cleanup can fail, expose an explicit completion result.

### [17.2]-[AUTOMATIC_DIFFERENTIATION]

Floating-point correlation terms such as `product(x, y) = x * y` can use `#[autodiff_forward(dproduct, Dual, Const, Dual)]`. Holding `y` fixed propagates `dx * y` as the output tangent. The integer kernel above has an exact arithmetic contract and does not serve as that primal. For a scalar loss summed over many floating-point samples, reverse mode propagates one output adjoint back to all active samples. Forward mode computes a Jacobian–vector product and reverse computes a vector–Jacobian product with possible saved or recomputed intermediates. `Duplicated` activity supplies shadow storage for mutable aggregates.

Autodiff attributes require an Enzyme-enabled toolchain, `-Zautodiff=Enable` and fat LTO. The implementation excludes functions accepting `dyn Trait`. `PrintTA` and `PrintAA` expose type and activity analysis. An output derivative across a discontinuous selector still needs a mathematical policy. [Autodiff](https://doc.rust-lang.org/nightly/std/autodiff/index.html) · [Compiler options](https://doc.rust-lang.org/nightly/unstable-book/compiler-flags/autodiff.html)

### [17.3]-[CPU_FEATURES]

Select a kernel at the widest scope that shares its execution requirements. Target-wide CPU settings allow its instructions throughout the build. A portable binary instead keeps a portable baseline and enters a `#[target_feature(enable = "avx2")]` function after establishing CPU support. Select once per buffer or at construction when the same callable serves later buffers. `#[cfg(target_feature = "avx2")]` follows the compilation target's features and cannot establish runtime support. [Target feature contract](https://doc.rust-lang.org/reference/attributes/codegen.html#the-target_feature-attribute) · [CPU detection](https://doc.rust-lang.org/std/macro.is_x86_feature_detected.html)

Choose `std::simd` under `portable_simd` for target-independent lane and mask operations. The same kernel still owns its alignment, tails and floating-point rules. When each state of a protocol determines its successor, the nightly `loop_match` experiment can lower a statically known transition directly to the next arm. Inspect optimized code for the concrete inputs before choosing a representation based on branch cost or expected fusion. [Portable SIMD](https://github.com/rust-lang/rust/issues/86656) · [Loop dispatch](https://doc.rust-lang.org/nightly/unstable-book/language-features/loop-match.html) · [Rust benchmarks](../benchmarks/rust.md)

## [18]-[LIBRARY_BOUNDARIES]

Choose a library operation by what ownership and shape the caller still needs after it returns. A short read can leave an owned prefix, and a parse error can leave the cursor at its successor. Borrowed slice windows are stable. The other rows name their nightly gates.

| [INDEX] | [OPERATION]             | [FEATURE]              | [OUTCOME]                                                      |
| :-----: | :---------------------- | :--------------------- | :------------------------------------------------------------- |
|  [01]   | `[T; N]::try_map`       | `array_try_map`        | Fixed array or error after prefix cleanup                      |
|  [02]   | `Iterator::next_chunk`  | `iter_next_chunk`      | Fixed array or owned partial group on a short read             |
|  [03]   | `slice::array_windows`  | Stable                 | Overlapping borrowed windows of fixed width                    |
|  [04]   | `Iterator::map_windows` | `iter_map_windows`     | Fixed-width loans from a one-pass producer inside the callback |
|  [05]   | `Iterator::try_collect` | `iterator_try_collect` | Failed item consumed, unread items intact                      |
|  [06]   | `Iterator::try_reduce`  | `iterator_try_reduce`  | Empty input, unseeded reduction or residual                    |
|  [07]   | `Result::is_ok_or`      | `is_ok_err_or`         | Accept every success and apply a predicate to errors           |
|  [08]   | `Vec::repeat_in`        | `vec_repeat`           | Clone one element repeatedly in the chosen allocator           |

[`Result::is_ok_or`](https://doc.rust-lang.org/nightly/std/result/enum.Result.html#method.is_ok_or) inspects only error payloads. `is_err_or` reverses the roles. Repeating an `Arc` with [`Vec::repeat_in`](https://doc.rust-lang.org/nightly/std/vec/struct.Vec.html#method.repeat_in) shares its allocation.

For a numeric field arriving as bytes, [`u32::from_ascii_bytes_radix`](https://doc.rust-lang.org/nightly/std/primitive.u32.html#method.from_ascii_bytes_radix) parses the borrowed field directly. Choose a radix in `2..=36` before parsing. An unsupported radix panics, while malformed digits produce a parse error.

`OnceLock::get_or_try_init` leaves the cell empty when its initializer fails. A retry can repeat any external effect performed before the error. Keep retryable effects in a protocol that can distinguish failed publication from partially completed work. [Array transforms](https://doc.rust-lang.org/nightly/std/primitive.array.html#method.try_map) · [Fallible iterator operations](https://doc.rust-lang.org/nightly/std/iter/trait.Iterator.html) · [Cell initialization](https://doc.rust-lang.org/nightly/std/sync/struct.OnceLock.html#method.get_or_try_init)

Operations over heterogeneous positions can generate flat tuple implementations up to their supported arity or recurse through nested products. Flat representations need an implementation per arity. Nested products admit inductive trait selection and encode the position as a type witness. The variadic generics design explores representing the pack directly. [Variadic generics design notes](https://github.com/rust-lang/lang-team/blob/main/src/design_notes/variadic_generics.md)

## [19]-[PROGRAMS]

### [19.1]-[PROCESS_ENTRY]

Turn process inputs into typed requests before acquiring resources for the selected operation. Capture configuration sources while they still have identities a diagnostic can name. Apply precedence once. For replacement settings, an explicit CLI value can short-circuit environment and file lookup when those sources have no other purpose. For settings that merge, read each required source and define how omission and an explicit empty value combine. Keep parser defaults out of a layer where absence means inherit. [Clap value sources](https://docs.rs/clap/latest/clap/parser/enum.ValueSource.html)

Keep stream transfer independent of the process. The entry point chooses the pathname and output stream, attaches diagnostic context and returns the result to the standard termination handler.

```rust
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::PathBuf;

use anyhow::Context;
use clap::Parser;

#[derive(Parser)]
#[command(version)]
struct Arguments {
    input: PathBuf,
}

fn transfer(mut input: impl Read, mut output: impl Write) -> io::Result<()> {
    io::copy(&mut input, &mut output)?;
    output.flush()
}

fn main() -> anyhow::Result<()> {
    let Arguments { input } = Arguments::parse();
    let file = File::open(&input).with_context(|| format!("open {}", input.display()))?;
    transfer(file, io::stdout().lock()).with_context(|| format!("copy {} to stdout", input.display()))
}
```

`Arguments::parse` handles help, version and usage exits before the program owns a file or locks output. Use `try_parse` when a host owns process exit. `Termination` renders a returned error through `Debug` and chooses the failure status. `with_context` keeps the underlying error and builds the diagnostic text only on failure. `ExitCode` lets commands with distinct status codes apply their own policy. When a pipeline treats a broken output pipe as successful completion, carry the stream's role in the error before applying that policy. `io::copy` returns a single `io::Error` for failures from either stream. Returning from `main` drops its locals. `process::exit` skips destructors on every thread's stack. [Argument parsing](https://docs.rs/clap/latest/clap/trait.Parser.html) · [Error context](https://docs.rs/anyhow/latest/anyhow/trait.Context.html) · [Termination](https://doc.rust-lang.org/std/process/trait.Termination.html) · [Copy errors](https://doc.rust-lang.org/std/io/fn.copy.html) · [Process exit](https://doc.rust-lang.org/std/process/fn.exit.html)

### [19.2]-[RUNTIME_OWNERSHIP]

Use a synchronous entry when ordinary blocking calls already provide the required concurrency. An async executable can use `#[tokio::main]` when its runtime configuration is fixed. Use a synchronous `main` and `Builder` when arguments select the runtime, startup failures need process-level handling or shutdown needs explicit ownership. Enable the drivers the service uses. A current-thread runtime drives its tasks while `block_on` runs. A multithreaded runtime keeps its workers active between calls. Libraries can expose futures, accept a runtime handle when they must spawn or return the task for the caller to own. Starting a runtime inside a reusable operation prevents its caller from directing that lifecycle. [Runtime builder](https://docs.rs/tokio/latest/tokio/runtime/struct.Builder.html) · [Runtime ownership](https://docs.rs/tokio/latest/tokio/runtime/struct.Runtime.html) · [Async entry attribute](https://docs.rs/tokio/latest/tokio/attr.main.html)

Install a termination listener before publishing readiness. A Unix `signal(SignalKind::terminate())` registers synchronously in a running Tokio context. `ctrl_c()` registers when first polled. Supervise task completion and shutdown signals in the same owner. Keep the trigger's meaning, such as an operator request or an unexpected worker exit, through cancellation and cleanup. [Unix signals](https://docs.rs/tokio/latest/tokio/signal/unix/fn.signal.html) · [Control-C registration](https://docs.rs/tokio/latest/tokio/signal/fn.ctrl_c.html)

- Close intake before draining. A bounded Tokio receiver still accepts sends through permits issued before closure. Drain until `recv` returns `None`
- Notify workers at a point where they can finish outstanding work or return it to its owner. A cancellation token communicates the request
- Join tracked workers and read both their operation results and `JoinError`s. Keep a failure that caused the stop visible after cleanup
- Use one shutdown deadline across the drain. On expiry, ask abortable tasks to stop and join them if cleanup must complete before return

`JoinSet::join_next` is cancel-safe in a race with a stop signal. Dropping the set requests aborts without waiting for their completion. `JoinSet::shutdown` aborts and joins, discarding task results. Use explicit joins when shutdown failures must reach the operator. A non-yielding task can delay cancellation, and started `spawn_blocking` work runs until its function returns. `Runtime::shutdown_timeout` bounds the caller's wait and can leave that work active. Give uncooperative work a child process when the host needs to terminate and reap it independently. [Graceful shutdown](https://tokio.rs/tokio/topics/shutdown) · [Receiver closure](https://docs.rs/tokio/latest/tokio/sync/mpsc/struct.Receiver.html#method.close) · [Task sets](https://docs.rs/tokio/latest/tokio/task/struct.JoinSet.html) · [Runtime shutdown](https://docs.rs/tokio/latest/tokio/runtime/struct.Runtime.html#shutdown)

### [19.3]-[HOST_ENTRY]

Hosts dictate the first callable symbol, its ABI and what memory is usable at entry. A `cdylib` can register the function the host loads and accept resources the host already owns. A freestanding program can use `#![no_std]` for the core prelude and `#![no_main]` when startup belongs to a target runtime. The target startup contract supplies stack setup and data initialization. Select an allocator and panic implementation when the program needs them. On Cortex-M, `cortex_m_rt::entry` calls `fn() -> !` after reset and RAM initialization. Use the target's linker layout and panic implementation. A custom entry symbol needs an explicit ABI, link placement and initialization contract of its own. [Crate startup attributes](https://doc.rust-lang.org/reference/crates-and-source-files.html) · [Cortex-M entry](https://docs.rs/cortex-m-rt/latest/cortex_m_rt/attr.entry.html) · [Panic handlers](https://doc.rust-lang.org/reference/panic.html#the-panic_handler-attribute)
