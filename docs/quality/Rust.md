# [RUST]

Edition 2024 is the baseline for capture and temporary scopes. On December 19, 2026, the published stable release is Rust 1.100.1 and the nightly reference is rustc `1.103.0-nightly (f80689d74)`. A later stabilization annotation in nightly source identifies the release line for that operation. Language gates, library gates, const stabilization and compiler flags govern separate uses. [Edition 2024](https://doc.rust-lang.org/edition-guide/rust-2024/index.html) · [Stable release history](https://github.com/rust-lang/rust/blob/1.100.1/RELEASES.md) · [December compiler and library source](https://github.com/rust-lang/rust/tree/f80689d74)

## [01]-[ALGEBRAS]

### [01.1]-[PROGRAM_SIGNATURE]

A base functor describes one layer of a recursive language. Here `Layer<A>` holds child results when an algebra collapses it, `Layer<Rc<Node>>` holds shared children in an inspectable graph, and `Layer<S>` holds new seeds when a coalgebra expands it. `map` lifts a transformation of child results through a single layer. The recursion lives outside every interpreter.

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

For exact arithmetic, the support function `h(S,d) = sup { d · p | p ∈ S }` maps union to maximum and translation to addition of a dot product. The implementation rounds finite operations and assumes nonnegative radii and finite intermediates. Axis directions give a bounding box. All directions recover the closed convex hull. A union of disjoint disks and its filled hull have identical supports despite disagreeing on membership in the gap. Minimum of two supports only bounds their intersection's support from above.

The banana split law equates one pure product fold with a pair of separate folds on a finite tree. Pairing the graph with its support uses the same projection rule at each node. Effectful algebras can observe different failure or emission order. A zygomorphism feeds the main algebra the auxiliary child summaries, so a rewrite can use a child's support without letting the rewrite change that summary. Extension traits over a common carrier can add operations independently of interpreters for the original signature. Changing the enum itself adds a case to every exhaustive interpreter. That choice is one form of the expression problem. [Typed final interpreters](https://okmij.org/ftp/tagless-final/) · [Tupling and recursion laws](https://maartenfokkinga.github.io/utwente/mmf91m.pdf)

### [01.2]-[INDEXED_BINDING]

A generic associated type (GAT) can index a carrier by object-language type. The branch takes a Boolean expression and offers two expressions with one common result type. The binder supplies one represented variable to a host closure.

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

A hylomorphism composes expansion and reduction without storing the intermediate tree. The call `hylo(&root, &|&node| node.0.map(Rc::as_ref), &|layer| support(direction, layer))` uses a borrowed `root: &Node` and gives a catamorphism over the unfolded tree. It visits the disk in `motif` twice because two edges reach that seed. With a fixed direction, a topologically evaluated graph can store one support per node ID. Pushing rotations down into children changes the query direction at each visit, so that interpreter needs a key containing both ID and direction or a carrier representing the whole support function.

| [INDEX] | [SCHEME]                  | [CHILD_EVIDENCE]                  | [EFFECT]                                                                                                     |
| :-----: | :------------------------ | :-------------------------------- | :----------------------------------------------------------------------------------------------------------- |
|  [01]   | Paramorphism              | Original subtree and result       | Reuse a child unchanged in a rewrite                                                                         |
|  [02]   | Zygomorphism              | Auxiliary summary and main result | Choose a rewrite from the child's independent analysis                                                       |
|  [03]   | Histomorphism             | Result annotated with descendants | Consult grandchildren by retained history. A shared ID still needs its own reuse policy                      |
|  [04]   | Anamorphism / apomorphism | Fresh seed or a complete subtree  | Expand a seed or splice existing structure without descending                                                |
|  [05]   | Fold fusion               | `h ∘ a = b ∘ map(h)`              | Replace `h ∘ fold(a)` with `fold(b)` under the pure laws. Different overflow behavior can break the equation |

A direct, non-tail-recursive fold holds one native activation per pending layer. Defunctionalization replaces pending continuation closures with explicit frames on a program-owned stack. `explicit_tail_calls` allows a compatible tail transfer using `become`. For union, `Visit(Id)` descends, `AfterLeft { right: Id }` records the other subtree, and `Join(f64)` retains the left result while the right runs. A trampoline evaluates those frames at constant native stack depth. An arena of `Layer<Id>` also avoids recursive destruction of owned child links. Interning under structural equality is hash-consing. An e-graph merges equivalent parents under congruence. In `egg`, `Analysis::merge` combines facts about equivalent terms and `Extractor` chooses a representative against a cost model. Two equivalent terms describe the same region. Taking the union of two distinct regions is a different algebra, even when both operations happen to use `max`. Tree-size extraction charges twice for the shared disk, and floating-point reassociation requires an explicit numeric model. [Recursion schemes](https://maartenfokkinga.github.io/utwente/mmf91m.pdf) · [Explicit tail calls](https://doc.rust-lang.org/nightly/unstable-book/language-features/explicit-tail-calls.html) · [E-class analysis](https://docs.rs/egg/latest/egg/trait.Analysis.html) · [Extraction costs](https://docs.rs/egg/latest/egg/trait.CostFunction.html)

## [02]-[PLACES_AND_PATTERNS]

A place expression designates storage. Field, dereference, indexing and downcast projections identify subplaces in MIR. A value expression used as a match scrutinee is evaluated into a temporary, while a place scrutinee can bind directly into existing storage. The pattern decides which projected components are borrowed, copied or moved. A wildcard leaves the corresponding place unread, while a named binding can move it. [Place and value contexts](https://doc.rust-lang.org/reference/expressions.html#place-expressions-and-value-expressions) · [Match scrutinees and binding](https://doc.rust-lang.org/reference/expressions/match-expr.html)

A decoder can normalize transport to one borrowed head and tail. `Ok(None)` represents a tombstone, while `Err(Malformed)` rejects input. A fragmented record uses its iterator as the boundary between consumed prefix and untouched suffix.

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

`find` consumes leading empty fragments and the first nonempty one, then `as_slice` borrows the remainder. The opcode pattern observes the head once. A malformed opcode followed by a valid one still fails. An opcode-only fragment leaves `first` empty and retains the tail. Slice patterns distinguish lengths. `@` binds a projected value in addition to constraining it, and match ergonomics give `opcode` type `&u8`. Edition 2024 restricts `ref`, `ref mut`, `mut` and reference patterns to fully explicit prefixes. Match-arm `if let` guards stabilized in 1.95. A guard borrows the candidate and defers by-value binding until arm selection. An or-pattern can run the guard on multiple alternatives. [Binding modes](https://doc.rust-lang.org/reference/patterns.html#binding-modes) · [Edition 2024 binding rules](https://doc.rust-lang.org/edition-guide/rust-2024/match-ergonomics.html) · [Rust 1.95](https://github.com/rust-lang/rust/blob/1.95.0/RELEASES.md)

The compiler checks usefulness by asking whether a pattern adds a value outside the preceding coverage. It splits overlapping constructor ranges and slice lengths into classes that the patterns distinguish. For exhaustiveness it asks whether a wildcard would cover a missing case. A guard can reject its pattern at runtime, so guarded patterns alone cannot establish coverage. A downstream match on a `#[non_exhaustive]` enum also needs a fallback for future constructors. A guarded arm, an experimental `guard_patterns` subpattern and a `pattern_type!` restriction occupy separate grammar and type-system positions. [Constructor splitting and validity](https://rustc-dev-guide.rust-lang.org/pat-exhaustive-checking.html) · [Non-exhaustive types](https://doc.rust-lang.org/reference/attributes/type_system.html#the-non_exhaustive-attribute) · [Guard patterns](https://doc.rust-lang.org/nightly/unstable-book/language-features/guard-patterns.html)

A labeled block receives a local result through `break 'frame value`. A `let else` alternative must diverge before the binding enters scope. `return` selects the function or closure, while a `try` block confines residuals and constructs its carrier from the tail expression. [Labeled block expressions](https://doc.rust-lang.org/reference/expressions/loop-expr.html#labelled-block-expressions) · [Let statements](https://doc.rust-lang.org/reference/statements.html#let-statements) · [Try blocks](https://doc.rust-lang.org/nightly/unstable-book/language-features/try-blocks.html)

## [03]-[TYPE_DISPATCH]

### [03.1]-[PROJECTED_OUTPUTS]

Rust's binary operator model is an open relation `(Self, Rhs) ↦ Output`. A local `Affine` can implement `Mul<Point, Output = Point>`, `Mul<Vector, Output = Vector>` and `Mul<Affine, Output = Affine>` for point action, vector action and composition. The operand types select the implementation. The result type follows from that selection, so two implementations differing only in `Output` overlap. The default `Rhs = Self` fills an omitted type argument.

The selected implementation supplies evidence for its result projection. A concrete chain can monomorphize to direct calls. Erasing an operation behind `dyn Trait<Input, Output = Value>` retains both endpoints while hiding implementation identity. The next operation must accept the erased representation if an intermediate type is erased too.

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

For `write::<File, Here, _>((file, (format, ())), bytes)`, the projection `C::Rest` normalizes to `(Format, ())`. The caller can carry that value into a later operation on the format even after a partial write fails. The file is consumed, so a retry protocol would need the writer and the progress already made in its output. For `(format, (file, ()))`, `There<Here>` derives the same remainder. Two occurrences of the same writer type leave unconstrained position inference ambiguous. An explicit index witnesses which authority the operation consumes. These are type-directed projection and HList sculpting. A runtime schema needs runtime membership evidence.

### [03.3]-[HIGHER_RANKED_SUBTYPING]

`fn(&str)` abbreviates `for<'a> fn(&'a str)`. It is a subtype of `fn(&'static str)`, even though both function-pointer types themselves satisfy `'static`. A covariant `Unique<T>` keyed by `TypeId::of::<T>()` can therefore be coerced from one key to another without running the second constructor. The uniqueness invariant fails. A field `PhantomData<fn(T) -> T>` makes the parameter invariant. Its function-pointer type models no owned `T`. If the abstraction also owns or can destroy a `T`, represent that relationship separately so auto traits and drop checking reflect the actual obligations.

| [INDEX] | [FORM]                                          | [DISPATCH_OR_STORAGE_CONSEQUENCE]                                                                                                                                      |
| :-----: | :---------------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `<D as Decode<F>>::Record`                      | Fully qualified associated projection. Disambiguates the implementation before selecting its member                                                                    |
|  [02]   | `for<'a> Fn(&'a T) -> &'a U`                    | A single callable must preserve the borrow relation at every caller-selected lifetime. A single outer `'a` is a weaker promise                                         |
|  [03]   | `impl Trait` in argument position               | Anonymous generic parameter. Two occurrences are independent. A repeated named parameter expresses equality                                                            |
|  [04]   | `Receiver<Target = T>` · `arbitrary_self_types` | Nightly method lookup can follow a custom receiver chain even when the wrapper cannot yield an ordinary dereference. Inherent method collisions become API constraints |

[Operator projection](https://doc.rust-lang.org/std/ops/trait.Mul.html) · [Indexed plucking in Frunk](https://docs.rs/frunk/latest/frunk/hlist/trait.Plucker.html) · [TypeId variance](https://doc.rust-lang.org/std/any/struct.TypeId.html#danger-of-improper-variance) · [Arbitrary receivers](https://doc.rust-lang.org/nightly/unstable-book/language-features/arbitrary-self-types.html) · [Metadata](https://doc.rust-lang.org/nightly/std/ptr/trait.Pointee.html)

## [04]-[CALLABLES_AND_ERASURE]

A generic function name with selected type arguments denotes a zero-sized function item with its own type. Early-bound lifetimes participate in the item type, while a late-bound lifetime remains universally quantified at the call. Coercion at a typed binding or at a join of compatible arms can turn distinct function items into a common `fn` pointer. A noncapturing closure can make the same conversion, while a capturing closure needs its environment. An `unsafe extern "C" fn(...)` pointer additionally fixes call safety and ABI. Function-pointer equality is unsuitable as a semantic identifier because code generation can duplicate or merge definitions. [Function item types](https://doc.rust-lang.org/reference/types/function-item.html) · [Function pointers](https://doc.rust-lang.org/std/primitive.fn.html)

```rust
struct Frame<P: ?Sized> {
    sequence: u64,
    payload: P,
}

fn bytes(frame: Box<Frame<[u8]>>) -> Option<(u64, [u8; 4])> {
    match &frame.payload {
        &[a, b, c, d] => Some((frame.sequence, [a, b, c, d])),
        _ => None,
    }
}
```

Passing a `Box<Frame<[u8; N]>>` to `bytes` structurally unsizes the box at the call. The last field is the only one depending on `P`, so slice metadata holds its original extent in the same allocation. The slice pattern recovers exactly four bytes as an owned array suitable for `u32::from_be_bytes`. A sized tail can also unsize to a dyn-compatible trait and attach vtable metadata. An inline unsized tail differs from a field containing `Box<dyn Trait>`, which stores a separate owner and leaves the containing type sized. Trait-object supertrait upcasts can change vtable metadata. [Composite unsizing and upcasting](https://doc.rust-lang.org/reference/type-coercions.html#unsized-coercions) · [Pointee metadata](https://doc.rust-lang.org/nightly/std/ptr/trait.Pointee.html)

An erased reference has two lifetime roles. In `&'call (dyn Transform + 'env)`, `'call` is the loan of the handle's pointee and `'env` bounds borrows inside the erased concrete type. `&'call dyn Transform` normally infers the object bound from the reference. A return type `Box<dyn Transform>` outside an expression normally defaults to `'static`, even when the outer computation has a shorter borrow. Publish `Box<dyn Transform + 'env>` when a heap-owned interpreter legitimately captures borrowed state. On nightly, `CoerceUnsized` can expose custom pointer coercions, `DispatchFromDyn` governs supported receiver dispatch, and `ptr_metadata` exposes construction and decomposition APIs. `Pointee::Metadata` is `()` for sized values and `usize` for slices. `DynMetadata<dyn Trait>` describes a vtable. Reassembly still requires metadata appropriate to the actual pointee. [Default object lifetime bounds](https://doc.rust-lang.org/reference/lifetime-elision.html#default-trait-object-lifetimes) · [DispatchFromDyn](https://doc.rust-lang.org/nightly/std/ops/trait.DispatchFromDyn.html) · [Pointer assembly](https://doc.rust-lang.org/nightly/std/ptr/fn.from_raw_parts.html)

## [05]-[LENDING_FAMILIES]

A front-coded dictionary decodes `(0, "car"), (3, "t"), (2, "t")` into `car`, `cart`, `cat` in reusable scratch storage. `Iterator::Item` is fixed for an iterator type. A row borrowing the cursor's scratch needs a result family indexed by each exclusive call.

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

## [06]-[SCOPED_CAPABILITIES]

A partition position needs evidence of its index range and partition identity. Private construction ties the index to the immutable table. An invariant lifetime beneath a fresh higher-ranked binder prevents callers from mixing positions from separate invocations, even over the same allocation.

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

fn pair<'data, T>(parts: &'data [&'data [T]]) -> Option<(&'data [T], &'data [T])> {
    partition::scope(parts, |a| {
        partition::scope(parts, |b| Some((a.take(a.resolve(0)?), b.take(b.resolve(1)?))))
    })
}
```

The marker places `'id` contravariantly in the function input and covariantly in its output, giving invariance. A shared-borrow marker alone would allow two brands to shorten toward a common lifetime. The callback introduces the fresh placeholder inside its bound. `R` and `'data` are already outside that binder. Returning a data slice is legal through `R`, while returning a branded slot would export the placeholder. In `pair`, substituting `b.take(a.resolve(0)?)` fails even though both partitions share the table. [Subtyping and variance](https://doc.rust-lang.org/reference/subtyping.html) · [GhostCell's generative token](https://docs.rs/ghost-cell/latest/ghost_cell/ghost_cell/struct.GhostToken.html#method.new)

`Slot` is affine. `take` consumes it, and a caller can discard it or resolve a new slot at the same index. Structure-changing operations need a separate rule. A view can retain a loan that prevents reordering, or a mutable arena can attach a generation to reused indices. The brand proves origin and the generation identifies a live occupant. Within a scope, an async continuation can suspend with a brand. Returning that future as `R` still requires a result type independent of the bound brand.

## [07]-[REDUCTIONS]

### [07.1]-[RESUMABLE_SEARCH]

A row can be absent, contain a malformed endpoint or describe a half-open interval. Search consumes through the first matching interval or first parse failure. Normal exhaustion, a successful stop and failure remain visible to the caller.

```rust
#![feature(try_blocks_heterogeneous)]

use std::num::ParseIntError;
use std::ops::Range;

fn covering<'a>(
    rows: &mut impl Iterator<Item = Option<[&'a str; 2]>>,
    point: i64,
) -> Result<Option<Range<i64>>, ParseIntError> {
    rows.flatten()
        .map(|[left, right]| try bikeshed Result<Range<i64>, ParseIntError> {
            left.parse()?..right.parse()?
        })
        .find_map(|row| row.map(|span| span.contains(&point).then_some(span)).transpose())
        .transpose()
}
```

`flatten` skips absent rows before parsing. The typed `try bikeshed Result<…>` scope keeps either parse residual in its row's result and skips the right endpoint after a failing left endpoint. The first transpose gives `find_map` no item for a miss and a stopping item for either a hit or an error. The second transpose restores the public error channel. Both stopping cases consume the decisive row. `Result::into_iter` yields zero elements on failure, so flattening there would erase errors. `Iterator::try_fold` can make a stop carry the partial reduction through `ControlFlow::Break((state, hit))`. A subsequent call resumes after the decisive item in either formulation. `bikeshed` is provisional grammar on the December nightly. [Heterogeneous try blocks](https://github.com/rust-lang/rust/issues/149488) · [Iterator cursor contract](https://doc.rust-lang.org/std/iter/trait.Iterator.html#method.try_fold) · [Transposition](https://doc.rust-lang.org/std/result/enum.Result.html#method.transpose)

A reducing step `(S, B) → ControlFlow<E, S>` pulls back along a projection `A → Option<B>`. Absence returns the incoming state, while a present value reaches the original step. This is contravariance in the input of the consumer. Here the producer skips absence before invoking the consumer. A tree walk can apply the same projection at its visitor boundary. Internal iteration gives the producer traversal control. The borrowed cursor exposes the remaining input to external iteration. Grouping needs a completion operation to emit the last buffered group. In a product consumer, stopping both projections on the first break differs from freezing one result and letting the other continue.

`Try::branch` separates a carrier's output from its colored residual. `Result<T, E>` uses `Result<!, E>`, while `ControlFlow<B, C>` uses `ControlFlow<B, !>` on this nightly. `Infallible` aliases `!` in the December source. `FromResidual` governs conversion at the enclosing boundary, including applicable `From` conversions for `Result` errors. Stable `?` and `try_fold` use the protocol for supported carriers. Naming or implementing the generalized traits requires `try_trait_v2`. [Try](https://doc.rust-lang.org/std/ops/trait.Try.html) · [FromResidual](https://doc.rust-lang.org/std/ops/trait.FromResidual.html)

### [07.2]-[SEMIRING_PATHS]

A topological traversal can evaluate `value[v] = ⨁ (value[u] ⊗ weight[u,v])` over incoming edges. The algebra distinguishes combining alternatives from extending a path. Additive zero describes an unreachable vertex and multiplicative one describes the empty path at the source. Distributivity is what permits folding all prefixes into one summary before extending them along a common outgoing edge.

| [INDEX] | [INTERPRETATION]           | [ALTERNATIVE] | [EXTENSION]             | [ZERO_ONE]   |
| :-----: | :------------------------- | :------------ | :---------------------- | :----------- |
|  [01]   | Boolean reachability       | OR            | AND                     | false / true |
|  [02]   | Path multiplicity          | addition      | multiplication          | 0 / 1        |
|  [03]   | Tropical shortest distance | minimum       | addition                | +∞ / 0       |
|  [04]   | Max-plus critical path     | maximum       | addition                | −∞ / 0       |
|  [05]   | Viterbi log score          | maximum       | addition of log weights | −∞ / 0       |
|  [06]   | Total log mass             | log-sum-exp   | addition of log weights | −∞ / 0       |

For min-plus over bounded integers, `Option<Cost>` can distinguish infinity from the greatest finite cost. Its derived order puts `None` first, so a derived `min` picks the wrong answer. Define addition of alternatives explicitly. Decide separately what overflowing a finite extension means. Two parallel edges from the source to one vertex make the path count two and reachability true. Deduplication before traversal is valid for Boolean reachability and changes the counting program. The counting reduction can factor identical extensions into multiplication by their multiplicity. To count only shortest paths, lift each finite cost to `(cost, ways)`. Extension adds costs and multiplies counts. Choice keeps the cheaper pair and sums counts on a tie. Thus `(5, 2) ⊕ (5, 3) = (5, 5)` and extending by `(2, 4)` yields `(7, 20)`. Lexicographic `min` silently loses three prefixes. The lifted choice loses idempotence even though projecting back to distance preserves it. Cycles require another evaluation strategy, and unrestricted path counting can diverge.

### [07.3]-[PARALLEL_FOLDS]

An ordered segment of charge deltas has three sufficient statistics. The empty prefix counts. Concatenating segments translates every right prefix by the left segment's net change.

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

`[3, -5, 2]` and its reverse both net zero. With capacity five the former admits only initial charge two, the latter only three. Ranges with the lower endpoint above the upper are empty. A segment tree can store the same triples, repair one edited leaf in logarithmic time and read feasibility at the root. `i128` covers the sum of any addressable slice of `i64` on a 64-bit target.

Independent partition summaries compose when `summary(xs ++ ys) = merge(summary(xs), summary(ys))` and the empty summary is an identity. Associativity permits regrouping, commutativity permits permutation, and idempotence permits duplicate contributions. A right-biased latest-update map permits an ordered reduction tree. An unordered reduction needs update timestamps with a deterministic tie-breaker if it is to recover the same winners.

Rayon’s `Producer` divides input, `Consumer` divides the reducing work, `Folder` accumulates within a partition, and `Reducer` joins partition results. `map_init` creates state as work splits. Its cardinality is unrelated to any promise of one scratch buffer per worker. `IndexedParallelIterator` carries exact partition positions. A filtering step loses that guarantee. Exact compaction can instead count by block, prefix-scan block counts, then write each block into a disjoint range.

For reproducible floating-point reductions, a fixed partition tree fixes one rounding schedule. A mathematically associative merge can still round differently when the partitioning changes. Compensated local sums reduce error, but merging those states requires a defined algorithm. A deterministic sum across arbitrary partitions needs stronger arithmetic, such as an exact accumulator for the supported input range and a single final rounding.

[Iterator folding](https://doc.rust-lang.org/std/iter/trait.Iterator.html#method.try_fold) · [Semiring parsing](https://aclanthology.org/J99-4004/) · [Rayon plumbing](https://docs.rs/rayon/latest/rayon/iter/plumbing/index.html) · [Parallel scans](https://www.cs.cmu.edu/~guyb/papers/Ble93.pdf)

## [08]-[EVENT_STREAMS]

### [08.1]-[CHANGE_POINT_MERGE]

An occlusion profile stores only the change points of a piecewise-constant map over half-open intervals. The value at a coordinate is the maximum active rank, with `None` as bottom. The caller chooses an ordered rank, such as `(priority, source_id)` for deterministic identity on ties. The sweep then operates on the chosen order.

```rust
use std::ops::Range;

use itertools::{EitherOrBoth, Itertools};

pub struct Profile<R>(Vec<(i64, Option<R>)>);

impl<R: Copy + Ord> Profile<R> {
    pub fn span(range: Range<i64>, rank: R) -> Self {
        Self(
            (!range.is_empty())
                .then(|| vec![(range.start, Some(rank)), (range.end, None)])
                .unwrap_or_default(),
        )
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
        &'p self, viewport: &Range<i64>,
    ) -> impl Iterator<Item = (Range<i64>, R)> + use<'p, R> {
        let Range { start, end } = *viewport;
        self.0[self.0.partition_point(|&(x, _)| x <= start).saturating_sub(1)..]
            .array_windows()
            .take_while(move |[(x, _), _]| *x < end)
            .filter_map(move |[(x, rank), (y, _)]| {
                let clip = start.max(*x)..end.min(*y);
                (!clip.is_empty()).then_some((clip, (*rank)?))
            })
    }
}
```

`EitherOrBoth` distinguishes an absent event from an event that clears an operand's current rank. At a shared coordinate, `Both` applies both changes before emitting the maximum. Consecutive deduplication keeps the first knot of each constant run. Each input already summarizes its active layers, so the scanner retains one active rank per operand.

For `A = 0..8`, `B = 2..6` and `C = 6..10` with `A < B < C`, the canonical knots are `0:A, 2:B, 6:C, 10:None`. B’s end and C’s start coincide. Exposing the left event first could invent a spurious reappearance of A. The endpoint at 8 disappears. A query for `4..9` returns `4..6:B` and `6..9:C`. Binary search finds the predecessor that establishes coverage at the left endpoint. Adjacent windows then stop at the first start outside the viewport, for logarithmic setup followed by a scan of intersecting knots. The closing knot completes the final window with no flush state. `use<'p, R>` lets the viewport die once its endpoints are copied.

A merge costs `O(m + n)` in input knots. A left fold over singleton profiles can be quadratic. Balanced merging costs at most `O(n log n)` for `n` initial spans because a level can only retain or discard input event coordinates. Pointwise maximum forms a join-semilattice. A left-biased tie rule can preserve associativity while making operand order observable. Worker-local source numbers can change the rank itself.

The winning rank suffices for subsequent maximum overlays. Arbitrary layer deletion needs suppressed contenders, and partial transparency needs a composition law over richer values. A sorted endpoint sweep with an active multiset can retain the information needed by deletions in a flat batch.

[Itertools 0.16 · merge join](https://docs.rs/itertools/0.16.0/itertools/trait.Itertools.html#method.merge_join_by) · [Consecutive deduplication](https://docs.rs/itertools/0.16.0/itertools/trait.Itertools.html#method.dedup_by_key) · [Slice partitioning](https://doc.rust-lang.org/std/primitive.slice.html#method.partition_point) · [Precise capturing](https://doc.rust-lang.org/reference/types/impl-trait.html#precise-capturing)

## [09]-[OPAQUE_TYPES]

A return-position opaque type has identity from its declaration and captured generic arguments. Each instantiation has one hidden type, so branches returning two distinct adapter or closure types need a common concrete representation. A return-position opaque type in a trait (RPITIT) is an anonymous associated return type chosen by each implementation. Stable generic consumers can use its declared bounds. Named associated types give them a projection for additional bounds. A hand-written future or erased pointer supplies a nameable stable implementation when a native future type cannot be named. Nightly `impl_trait_in_assoc_type` lets the associated definition itself be opaque. [Opaque types and RPITIT](https://doc.rust-lang.org/reference/types/impl-trait.html), [opaque associated type tracking](https://github.com/rust-lang/rust/issues/63063).

| [INDEX] | [INTERFACE]                                                 | [CONSEQUENCE]                                                                                                                 |
| :-----: | :---------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `fn run(&self) -> impl Iterator<Item = Item>`               | Consumers rely on declared capabilities. An implementation can pick an adapter without exposing its path                      |
|  [02]   | `type Iter<'a>: Iterator where Self: 'a`                    | Generic consumers can project `T::Iter<'a>` and constrain the family where an operation needs it                              |
|  [03]   | `type Iter<'a> = impl Iterator<Item = Item> where Self: 'a` | Gated associated opaque definition. The trait names the family and the impl hides its concrete return                         |
|  [04]   | `type Saved = impl Trait` with `#[define_opaque(Saved)]`    | Gated reusable opaque alias. Defining items agree on one hidden type, distinct from independent RPITs                         |
|  [05]   | `impl Trait + use<'store, T>`                               | Permit capture only of named parameters. Type and const generics in scope must appear, so name an APIT parameter if necessary |
|  [06]   | `impl Trait + 'store`                                       | Require the hidden type to outlive `'store`. Edition 2024 capture can still include unrelated lifetime parameters             |
|  [07]   | `Pin<Box<dyn Future<Output = R> + Send + 'a>>`              | Stable erased lifetime-dependent future, with boxing and virtual polling as part of the representation                        |

A borrowed callback that suspends has a family of call futures. With `impl for<'a> AsyncFnMut(&'a mut [u8])`, the returned future can borrow both the argument and the callable, and the next exclusive call must wait until the earlier future releases its borrow. With `impl for<'a> FnMut(&'a mut [u8]) -> F`, `F` is chosen outside the binder. It cannot express a different future type as a function of each argument borrow. A closure returning an async block can clone a handle into an independent owned future, while an async closure can lend its captured state. `move` describes how captures enter the closure. The capture’s use determines whether an ordinary closure implements `Fn`, `FnMut`, or only `FnOnce`. Its owned references can still borrow external storage. [Async closures and call families](https://blog.rust-lang.org/2025/02/20/Rust-1.85.0/), [closure types and async lending](https://doc.rust-lang.org/reference/types/closure.html).

A receiver can be `Send` while a method's future retains thread-local state. Nightly `return_type_notation` lets a consumer of `S: PageSource` add `S::read(..): Send` to constrain that particular hidden return. Spawning also needs the future's output to meet the runtime's bounds. A stable trait can promise `fn read(&self, …) -> impl Future<Output = Page> + Send` when every implementation can meet the stronger contract. Copying a key or cloning a handle before creating the future can remove the receiver borrow from the future. [Return type notation](https://github.com/rust-lang/rust/issues/109417) · [Tokio spawn bounds](https://docs.rs/tokio/latest/tokio/task/fn.spawn.html)

## [10]-[SUSPENSION_AND_CANCELLATION]

Reserve channel capacity before moving a pending value. The callback takes a fresh mutable slot each time, and its inner async callback can borrow the sender returned by the permit.

```rust
use tokio::sync::mpsc::Sender;
use tokio::sync::mpsc::error::SendError;

fn enqueue<T, R>(
    sender: Sender<T>,
    mut receipt: impl AsyncFnMut(&Sender<T>) -> R,
) -> impl AsyncFnMut(&mut Option<T>) -> Result<Option<R>, SendError<()>> {
    async move |slot: &mut Option<T>| match (sender.clone().reserve_owned().await?, slot.take()) {
        (permit, Some(value)) => Ok(Some(receipt(&permit.send(value)).await)),
        (_, None) => Ok(None),
    }
}
```

The first suspension owns a sender clone and borrows the caller's slot. The slot still contains the pending value if reservation fails or the future is dropped there. Cancelling loses the reservation's queue position. After acquisition, taking the slot and consuming the permit transfer the value without another suspension. An empty slot still waits for capacity, then drops the unused permit. This ordering suits a producer for which readiness is the first observable operation. A source allowed to skip that wait can offer a separate operation accepting only a present item. At the receipt suspension the channel already owns the item, and the callback borrows the returned sender. Moving `slot.take()` before reservation would put the pending value under the future's destructor. Enqueueing establishes neither receipt nor processing by the worker. [Owned reservation](https://docs.rs/tokio/latest/tokio/sync/mpsc/struct.Sender.html#method.reserve_owned) · [Owned permit](https://docs.rs/tokio/latest/tokio/sync/mpsc/struct.OwnedPermit.html)

The initial future owns its captures before first poll. A suspended state retains its child future and locals needed for resumption or destruction. A by-reference capture can require `Sync` before poll. Moving data extraction outside the async body changes the initial state.

A `!Send` guard can outlive its final borrow when a match scrutinee retains the temporary. Produce an owned answer inside a nested block to end the guard before suspension. Edition 2024 narrows certain `if let` and block tail temporary scopes. A `match` can retain a longer scrutinee lifetime. [Edition 2024 temporary scopes](https://doc.rust-lang.org/edition-guide/rust-2024/temporary-tail-expr-scope.html), [if-let scope](https://doc.rust-lang.org/edition-guide/rust-2024/temporary-if-let-scope.html), [destructors](https://doc.rust-lang.org/reference/destructors.html).

MIR drop elaboration destroys initialized projected places, including along unwind edges. A user destructor can inspect its entire value, so moving a field out of a type with `Drop` is restricted. `Option::take` transfers a resource while leaving a valid empty field for the parent destructor. Safe forgetting means a guard can release a resource on drop but cannot require clients to finish a transaction. [MIR drop elaboration](https://rustc-dev-guide.rust-lang.org/mir/drop-elaboration.html), [drop check](https://doc.rust-lang.org/nomicon/dropck.html), [forget](https://doc.rust-lang.org/std/mem/fn.forget.html).

Pinning commits an address-sensitive pointee to its location until destruction. The drop guarantee also forbids reusing its storage before destruction, even when the underlying bytes can be accessed by unsafe code. Structural pin projection decides which fields inherit that contract. For a wrapper containing an active child future and a movable metadata buffer, a projection can give `Pin<&mut Child>` for polling and `&mut Buffer` for replacement. Once the child is structurally pinned, the wrapper's `Unpin` behavior and destructor must honor that projection. `Pin<Box<F>>` owns the allocation and `Pin<&mut F>` borrows pinned storage. Either handle can move while retaining the same pointee. Choosing `F = dyn Future<Output = T>` independently erases the concrete future. [Pin contract, drop guarantee and structural projection](https://doc.rust-lang.org/std/pin/#projections-and-structural-pinning)

The same identity constraint applies when a Tower service reserves capacity during readiness. Move the ready instance into the future or call it before wrapping its returned future. A clone can represent an instance without that reservation. [Tower readiness and cloning](https://docs.rs/tower-service/latest/tower_service/trait.Service.html#be-careful-when-cloning-inner-services)

`coroutines` and `coroutine_trait` expose three channels. `Coroutine<R>::resume(Pin<&mut Self>, R)` yields `CoroutineState<Yield, Return>`, so the resume argument, intermediate yield and final result have independent types. Under `gen_blocks`, a `gen move` block expresses a lazy producer with its own state retained over `yield`. Its iterator interface chooses a narrower observation of the coroutine. Async futures instead return `Poll::Pending` with a wakeup protocol and complete once. `AsyncIterator::poll_next` under `async_iterator` and `for await` under `async_for_loop` give repeated async production, while a lending async cursor needs a result family indexed by each call's borrow. Nightly `async_fn_in_dyn_trait` experiments with erasing async methods directly. A stable boxed future commits explicitly to allocation and dynamic polling. `AsyncDrop::drop(self: Pin<&mut Self>)` under `async_drop` experiments with suspension during destruction. A result-bearing completion operation can express recoverable close failure or caller-selected retry. [Coroutine protocol](https://doc.rust-lang.org/nightly/std/ops/trait.Coroutine.html) · [Generator blocks](https://doc.rust-lang.org/nightly/unstable-book/language-features/gen-blocks.html) · [Async iteration syntax](https://doc.rust-lang.org/nightly/unstable-book/language-features/async-for-loop.html) · [Async dyn method experiment](https://github.com/rust-lang/rust/issues/133119) · [AsyncDrop](https://doc.rust-lang.org/nightly/std/future/trait.AsyncDrop.html)

## [11]-[COHERENCE_AND_SOLVERS]

Trait arguments select possible implementations and associated projections describe their results. In `write`, the solver normalizes `<(Format, (File, ())) as Pluck<File, There<Here>>>::Rest` by selecting the tail impl first. Its obligation for `(File, ())` selects the head impl and returns `()`, leaving `(Format, ())`. A bound `Decode<Format, Record = T>` equates a projection, while `Decode<Format, Record: Display>` asks for a capability of the projected type. [Associated types and bounds](https://doc.rust-lang.org/reference/items/associated-items.html#associated-types).

The parameter environment supplies assumptions used to check generic bodies. A projection can remain abstract until instantiation. The next solver uses `NormalizesTo` to seek an underlying term and `AliasRelate` when equality depends on normalization. Projections with different arguments can agree when a blanket impl selects the same output for both. Comparing only projection arguments would miss the equality and potential overlap. [Normalization and alias equality](https://rustc-dev-guide.rust-lang.org/normalization.html) · [Next-solver changes](https://rustc-dev-guide.rust-lang.org/solve/significant-changes.html)

Canonicalization replaces caller-local inference variables with canonical variables carrying universe information so queries can be reused. A `for<'a>` goal introduces a rigid placeholder in a new universe. Solving outer `R` in `scope` cannot use the inner brand. Well-formed reference types can imply outlives bounds. Coinduction can prove recursive `Send` goals, while `type Output = <Self as Trait>::Output` supplies no term for normalization. [Canonicalization](https://rustc-dev-guide.rust-lang.org/solve/canonicalization.html) · [Coinduction and productive cycles](https://rustc-dev-guide.rust-lang.org/solve/coinduction.html) · [Implied bounds](https://doc.rust-lang.org/reference/trait-bounds.html#implied-bounds)

The orphan rule scans `Self` and trait arguments in order. A foreign trait with a local type late in the argument list can reject an uncovered parameter appearing before that local type. A fundamental wrapper such as `Box<Local>` can respect locality of the wrapped type, yet `Box<T>` leaves `T` uncovered. A blanket implementation of a local extension trait over all iterators rules out conflicting implementations for covered special cases. A newtype confines the behavior to an explicit adapter. A negative impl is a compatibility commitment. Absence of a positive impl can still leave another crate free to add one. Nightly `min_specialization` permits constrained forms of compiler-selected overlap. A runtime predicate remains part of the selected implementation's execution. [Coherence and orphan rules](https://doc.rust-lang.org/reference/items/implementations.html#trait-implementation-coherence), [negative impls](https://github.com/rust-lang/rust/issues/68318), [specialization](https://github.com/rust-lang/rust/issues/31844).

Stable free type aliases expand to their right-hand sides. Writing `type Owned<T: Clone> = Box<T>` does not turn the alias into a proof of `T: Clone` at its use sites. A wrapper or an operation can declare the invariant at a boundary where Rust enforces it. Nightly `checked_type_aliases` experiments with checking declaration well-formedness, enforcing bounds at alias uses and changing the privacy rules. An inherent associated type would let a family belong to its concrete receiver type, while a trait-associated family establishes projection through a selected impl. `associated_type_defaults` experiments with defaulting that projection in trait declarations. Inside a generic trait method a default that implementations can override provides weaker equality evidence than a declared bound. [Checked type aliases](https://github.com/rust-lang/rust/issues/112792) · [Inherent associated types](https://github.com/rust-lang/rust/issues/8995) · [Associated type defaults](https://github.com/rust-lang/rust/issues/29661)

### [11.1]-[LOWERING_STAGES]

| [INDEX] | [STAGE]                                                | [WHAT_TO_INSPECT]                                                                                                                                                                                                        |
| :-----: | :----------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Macro expansion and resolution · `-Zunpretty=expanded` | Generated declarations, impl heads and expansion order. Pretty-printed text loses syntax contexts used by hygiene                                                                                                        |
|  [02]   | HIR and type checking · THIR construction              | Resolution, inferred types and adjustments feed typed bodies. Exhaustiveness, unsafety and explicit tail-call checking use THIR                                                                                          |
|  [03]   | MIR borrow checking · `-Zdump-mir=<filter>`            | Control-flow points, projected places, loans, moves and liveness. `-Zpolonius=next` selects experimental loan reasoning                                                                                                  |
|  [04]   | Trait solving · `-Znext-solver=globally`               | Select the next solver for bodies as well as coherence. `-Zassumptions-on-binders` exercises higher-ranked assumptions, includes `min_coroutines` and `constraints` modes on this nightly, and implies the global solver |
|  [05]   | MIR transform and interpretation                       | Drop elaboration follows initialization state. Coroutine transformation creates state-dependent storage and drop paths. CTFE interprets MIR for required constants                                                       |
|  [06]   | Monomorphization · `-Zprint-mono-items`                | Observe concrete reachable definitions collected for codegen. One generic source item can generate several concrete instances                                                                                            |
|  [07]   | Backend · `--emit=llvm-ir`                             | Observe optimized code for a concrete instantiation and target. Debug format choices, target features and LTO can change what reaches this stage                                                                         |

rustc organizes these operations as queries. A red–green incremental dependency graph can reuse a result when its inputs stay green, or when recomputation produces the same fingerprint. Downstream work therefore follows query dependencies and results. A change in a public generic implementation can still require code generation in another crate that instantiates it. [Compiler overview](https://rustc-dev-guide.rust-lang.org/overview.html) · [THIR](https://rustc-dev-guide.rust-lang.org/thir.html) · [Monomorphization collection](https://rustc-dev-guide.rust-lang.org/backend/monomorph.html) · [Red–green queries](https://rustc-dev-guide.rust-lang.org/queries/incremental-compilation.html)

`values.push(values.len())` reserves a two-phase mutable receiver loan, reads length, then activates exclusivity at the call. `Vec::push(&mut values, values.len())` creates an explicit mutable reference while evaluating the first argument and is rejected. The distinction comes from the receiver adjustment's reservation and activation. Non-lexical regions follow MIR control flow, so last use can end a borrow while the borrowed owner's destruction remains scheduled. [Two-phase borrows](https://rustc-dev-guide.rust-lang.org/borrow-check/two_phase_borrows.html) · [MIR borrow checking](https://rustc-dev-guide.rust-lang.org/borrow_check.html)

## [12]-[CAPTURE_AND_REBORROWING]

### [12.1]-[CAPTURE_MODES]

The capture path is a place, possibly truncated to an ancestor. The capture mode determines how the environment obtains it. The call trait follows from what the body does with the environment. These three decisions are independent enough that a `move` closure can still implement `Fn`, and a closure with no `move` can be `FnOnce` because the body consumes a captured field.

| [INDEX] | [SPELLING]                                       | [CONTRACT_AND_EDGE_CASE]                                                                                                                                                                      |
| :-----: | :----------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `move \|x\| state.lookup(x)`                     | Own the captured place, possibly a reference. Repeated shared use permits `Fn`. A borrowed referent can still bound the environment’s lifetime                                                |
|  [02]   | `async move \|row\| sink.write(row).await`       | Capture into an async closure. A call future may then reborrow the closure. `move \|row\| async move { … }` constructs an ordinary closure whose body transfers values into a separate future |
|  [03]   | `for<'a> \|s: &'a str\| -> &'a str { s.trim() }` | `closure_lifetime_binder` places the universal binder on the literal. The explicit signature relates each returned borrow to that invocation                                                  |
|  [04]   | `\|\| move(value)`                               | `move_expr` experiments with explicit capture of an individual value. Selecting an owned capture does not imply that repeated calls can move it out                                           |
|  [05]   | `x.use` · `use \|x\| …`                          | `ergonomic_clones` introduces capture behavior governed by `UseCloned`. In particular, cloning a reference-counted owner extends storage lifetime and modifies a counter                      |
|  [06]   | `&raw const packed.field`                        | Construct a raw place pointer without first creating an unaligned reference. Closure precision can still truncate at the packed object                                                        |
|  [07]   | `value.match { … }` · `deref!(pattern)`          | `postfix_match` keeps a long producer next to its elimination. `deref_patterns` changes matching through supported smart pointers. The latter affects borrowing and movement                  |

Unique immutable capture arises when a closure both needs shared access to a binding holding `&mut T` and mutates through it. An ordinary shared borrow of that binding would permit incompatible aliases. A mutable capture would require the binding itself to be mutable. This capture kind has no standalone type spelling. A dereference through a shared reference, a packed aggregate, indexing and an arbitrary `Deref` can change which prefix is captured. `Box` receives special treatment. Disjoint capture also changes when uncaptured siblings are dropped and which fields contribute to `Send`.

### [12.2]-[CAPABILITY_SUPPRESSION]

`SyncView<T>` is a useful inversion of the usual synchronization problem. It can be `Sync` for a `!Sync` payload because a shared view then provides no shared access to that payload. Exclusive access still reaches it. `SyncView::from_pin_mut` and `as_pin_mut` preserve the pinning relation. This solves an interface whose mutable worker field unnecessarily makes unrelated shared queries non-`Sync`. It supplies neither concurrent mutation nor permission to move a `!Send` value across threads.

- Exclusive reborrow. The nightly `reborrow` experiment introduces `#[derive(Reborrow)]` for eligible aggregates. A shorter exclusive reborrow disables use of the source for the overlapping lifetime. `#[derive(CoerceShared)]` with `#[coerce_shared(Target)]` describes the shared counterpart, whose target must be `Copy`. This is a loan, unlike an independently usable duplicate of an exclusive handle
- Size hierarchy. In the experimental `sized_hierarchy`, `Sized: MetaSized` and `MetaSized: PointeeSized`. The first provides static size, the second a size derivable from pointer metadata, the third permits a pointee with no available size. A pointer operation that merely transports identity needs less evidence than one constructing a value or a slice
- Mobility and forgetting. `move_trait` investigates `T: ?Move`. `forget_trait` explores restrictions on skipping destruction. The December library still labels parts of the latter design unsupported. Sound stable abstractions must tolerate safe forgetting and use the existing pin contract for address-sensitive values
- Drop checking. A live use and a pending destructor impose different outlives requirements. `unsafe impl<#[may_dangle] T> Drop for …` under `dropck_eyepatch` weakens the requirements for an asserted unused parameter. Owned elements with drop glue can restore transitive obligations. Phantom ownership, variance and destructor access must agree

[Capture modes](https://doc.rust-lang.org/reference/types/closure.html) · [Explicit binders](https://github.com/rust-lang/rust/issues/97362) · [Move expressions](https://github.com/rust-lang/rust/issues/155050) · [UseCloned](https://doc.rust-lang.org/nightly/std/clone/trait.UseCloned.html) · [SyncView](https://github.com/rust-lang/rust/blob/f80689d74e29de2854c17080202a458e0a690646/library/core/src/sync/sync_view.rs) · [Marker definitions](https://github.com/rust-lang/rust/blob/f80689d74e29de2854c17080202a458e0a690646/library/core/src/marker.rs) · [Drop checking](https://doc.rust-lang.org/nomicon/phantom-data.html)

## [13]-[PROVENANCE_AND_LAYOUT]

Representation restrictions become contracts at the boundary between initialized values and storage. Size, alignment, validity, niche availability, calling convention and allocation ownership answer different questions.

| [INDEX] | [REPRESENTATION]                       | [CONSEQUENCE]                                                                                                                                                           |
| :-----: | :------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `Option<NonZeroU32>`                   | A documented niche uses zero for absence. `MaybeUninit<NonZeroU32>` admits other memory states, so an enclosing `Option` loses the original niche guarantee             |
|  [02]   | `#[repr(transparent)]`                 | An eligible wrapper has its principal field's layout and ABI. That guarantee alone does not establish the same niche for the enclosing type                             |
|  [03]   | `#[repr(C)]`                           | Selects the marked aggregate's C layout rules. Nested fields keep their own representations, and padding can remain uninitialized                                       |
|  [04]   | `#[repr(packed)]` · `&raw const field` | A field can be unaligned. Form a raw borrow before an unaligned read, because an intermediate reference already requires alignment                                      |
|  [05]   | `UnsafeCell<T>`                        | Shared references can reach mutable cell storage through the cell's API. Exclusive references still require exclusivity, and concurrency still requires synchronization |
|  [06]   | `NonNull<T>`                           | A non-null covariant pointer. A wrapper exposing writes through it must account for variance and borrowing in its own interface                                         |

`UnsafeCell<T>` preserves `T`'s layout while it changes aliasing permissions and can lose an outer niche. Substituting `UnsafeCell<NonNull<T>>` for `NonNull<T>` inside a larger type is therefore a different operation from substituting at the outer boundary. `repr(C)` also does not initialize padding or stabilize a native Rust field's layout. Decode bytes into eligible values before constructing references to typed fields. [Type layout](https://doc.rust-lang.org/reference/type-layout.html) · [Option representation](https://doc.rust-lang.org/std/option/#representation) · [UnsafeCell memory layout](https://doc.rust-lang.org/std/cell/struct.UnsafeCell.html#memory-layout) · [NonNull variance](https://doc.rust-lang.org/std/ptr/struct.NonNull.html)

A pointer's address and its allocation provenance participate in different operations. A tagged node pointer can clear the tag with `map_addr` and preserve its provenance. Reconstructing the same number from arbitrary bytes supplies no allocation authority. Two arrays with adjacent addresses still belong to two allocations, so a pointer into one cannot justify a typed slice spanning both. When deriving disjoint references, allocation extent, alignment, initialization and overlapping use each need their own justification. A safe split from a single valid slice establishes the non-overlap through its partition of the input loan. [Strict provenance](https://doc.rust-lang.org/std/ptr/index.html#strict-provenance) · [Raw slice construction](https://doc.rust-lang.org/std/slice/fn.from_raw_parts.html) · [Undefined behavior](https://doc.rust-lang.org/reference/behavior-considered-undefined.html)

Under nightly `array_try_map`, `[first, second].try_map(std::fs::File::open)` owns each initialized file until the full array succeeds. Failure opening the second drops the first. An in-place decoder using `Vec::spare_capacity_mut` has to represent that prefix ownership itself. Its guard destroys initialized `MaybeUninit<T>` slots on failure, and a successful `set_len` transfers their drop obligations to the vector. A length advanced too early makes drop glue visit uninitialized memory. A length advanced too late without the guard leaks the prefix on unwind. Nightly `TrustedLen` supplies a length obligation for unchecked writes that safe `ExactSizeIterator` cannot establish. [Vec spare capacity](https://doc.rust-lang.org/std/vec/struct.Vec.html#method.spare_capacity_mut) · [MaybeUninit initialization invariants](https://doc.rust-lang.org/std/mem/union.MaybeUninit.html#initialization-invariant) · [TrustedLen](https://doc.rust-lang.org/nightly/std/iter/trait.TrustedLen.html)

The nightly `transmutability` experiment exposes directional evidence through `TransmuteFrom<Source, ASSUMPTIONS>`. A destination can impose stricter validity than its source even when layouts have equal size. Supplying an assumption elects which obligation the caller will uphold, such as alignment of references embedded in the value. An accepted conversion under a particular assumption is conditional evidence. It cannot be transferred to a different source type, a changed representation or differently justified reference. [TransmuteFrom](https://doc.rust-lang.org/nightly/std/mem/trait.TransmuteFrom.html) · [Assumption parameters](https://doc.rust-lang.org/nightly/std/mem/struct.Assume.html)

### [13.1]-[ALLOCATOR_IDENTITY]

Rust 1.100 stabilized `Allocator` and allocator-parameterized owners such as `Vec<T, A>`. The same transition `Vec<T, A>::into_boxed_slice` can remove the mutable length and capacity interface while carrying allocator authority into `Box<[T], A>`. The conversion can discard excess storage, so it does not establish address stability. A borrowed arena allocator can tie allocation lifetime to the owning arena without exposing that owner in each value's element type. For raw parts, preserve a fitting layout and an equivalent allocator when reconstructing ownership. `AllocatorClone` still requires nightly `allocator_ext` and specifies when cloning preserves that equivalence. A successful `grow` or `shrink` transfers the allocation to the returned block, and an error leaves the original live. [Allocator contracts](https://doc.rust-lang.org/std/alloc/trait.Allocator.html) · [AllocatorClone](https://doc.rust-lang.org/nightly/std/alloc/trait.AllocatorClone.html) · [Boxed slice conversion](https://doc.rust-lang.org/std/vec/struct.Vec.html#method.into_boxed_slice)

For an address-sensitive record, allocation, initialization and pinning require a different order. Construct the record at its final address before installing any self-dependent relation. A crate can model the constructor as a fallible in-place initializer, receiving the destination place and owning cleanup of its initialized fields on failure. The Rust for Linux `PinInit<T, E>` contract composes such initializers and only exposes the pinned owner after success. Moving a fully built self-referential value into `Box::pin` would already violate its address dependency. A future can instead establish such a dependency on its first pinned poll. [Rust for Linux pinned initialization](https://rust.docs.kernel.org/pin_init/index.html) · [Pinning address-sensitive types](https://doc.rust-lang.org/std/pin/#pinning-as-a-library-contract)

At a loadable boundary, `extern "C"` selects a function ABI. Rust 2024 `unsafe extern "C"` blocks put responsibility for the declarations on their author. `#[unsafe(export_name = "...")]` selects a symbol and assumes global naming obligations independently of ABI. Values crossing the boundary need compatible representations and a defined allocation owner. `extern "C-unwind"` selects an unwinding ABI. An opaque handle with a consuming release entry point keeps allocator and destructor choices on the originating side. [External blocks](https://doc.rust-lang.org/reference/items/external-blocks.html) · [ABI attributes](https://doc.rust-lang.org/reference/abi.html) · [FFI and unwinding](https://doc.rust-lang.org/nomicon/ffi.html#ffi-and-unwinding)

## [14]-[CONSTANT_EVALUATION]

CTFE interprets MIR in the target's environment, including target integer widths. A `const fn` can also run at runtime. Inline `const { … }` sees enclosing parameters, while nested const items have separate scope. Eligible borrows can promote to static storage. A `const` has no unique address, while one `static` has allocation identity even inside a generic item. [Constant evaluation](https://doc.rust-lang.org/reference/const_eval.html) · [Const blocks](https://doc.rust-lang.org/reference/expressions/block-expr.html#const-blocks) · [Statics and generic scopes](https://doc.rust-lang.org/reference/items/static-items.html#statics--generics)

rustc uses different constant representations for codegen and type checking. A MIR `ConstValue` can represent data emitted through an interpreted allocation. A type-level valtree uses canonical leaves and branching determined by the type, allowing the solver to compare structural values. An address or active union field cannot be inferred from that tree. The fact that a body can be evaluated at compile time therefore establishes neither eligibility as a const parameter type nor symbolic equality of generic arguments. [MIR constants and valtrees](https://rustc-dev-guide.rust-lang.org/mir/index.html#representing-constants) · [CTFE entry points](https://rustc-dev-guide.rust-lang.org/const-eval.html)

### [14.1]-[LAYOUT_DERIVATION]

Two packed formats declare each field's exclusive upper bit index, counted from the least-significant bit. Each next field begins at its predecessor's endpoint. One sequence therefore determines all bit ranges and the result cardinality.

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

fn read(fields: &[(u32, Sign)], word: u32, index: usize) -> Value {
    let (end, sign) = fields[index];
    let start = fields[..index].last().map_or(0, |&(end, _)| end);
    let aligned = word << (u32::BITS - end);
    match (sign, u32::BITS - (end - start)) {
        (Sign::Signed, shift) => Value::Signed((aligned as i32) >> shift),
        (Sign::Unsigned, shift) => Value::Unsigned(aligned >> shift),
    }
}

pub fn decode(word: u32, layout: Layout) -> impl Iterator<Item = Value> {
    let fields = layout.fields();
    (0..fields.len()).map(move |index| read(fields, word, index))
}

pub fn decode_fixed<const L: Layout>(word: u32) -> [Value; gca!(FIELD_COUNT::<L>)] {
    core::array::from_fn(|index| read(L.fields(), word, index))
}
```

Strictly increasing endpoints through bit 32 define contiguous nonempty fields. The left shift moves the field's highest bit to bit 31, and arithmetic right shift extends its sign. The fixed shape drives `from_fn` directly, so no cursor or exhaustion case participates in construction. For `Motion`, the word `0x12_7FF_FFF` yields `Signed(-1)`, `Signed(2047)`, `Unsigned(18)`. Runtime `decode` selects a field table per word and returns one iterator type. Fixed `Normal` and `Motion` return different array types. A runtime boundary can preserve the alternatives in an enum or erase their lengths.

The fixed entry point uses `-Znext-solver=globally` on the December nightly. The const item body computes the count, and the argument `gca!(FIELD_COUNT::<L>)` supplies the symbolic name to the type system. Instantiation can let the backend inline the one selected field table and unroll the decoder. Reachable layout instantiations can each generate code. Keep the value-level `decode` entry for cases that share one implementation or choose a new layout per word. Further const parameters multiply the possible instances even when only one parameter changes the result type. [Structural const parameter tracking](https://github.com/rust-lang/rust/issues/154042) · [Generic const arguments](https://blog.rust-lang.org/inside-rust/2026/10/02/generic-const-args-and-you/) · [Mono-item collection](https://rustc-dev-guide.rust-lang.org/backend/monomorph.html)

`ConstParamTy` and `min_adt_const_params` govern eligibility of an ADT as a parameter. In December the fields must be at least as visible as their struct, so a structurally admissible public type cannot hide a field through that derive. A closed policy enum can encode admissible combinations as variants, or a private const parameter can stay behind a public operation. Constructing an eligible ADT with a generic constituent such as `gca!(Window { width: N, overlap: true })` requires `gca_adts` in addition to the minimal const-argument gates. The symbolic expression subset accepts eligible constructors and paths. `gca!(N + 1)` exceeds that grammar. Define `const NEXT<const N: usize>: usize = N + 1` under `generic_const_items` and `gca_const_items`, then pass `gca!(NEXT::<N>)`. Two opaque const item bodies can fail to unify before concrete evaluation even when they later produce the same number. Defining a transparent item with a `gca!` right-hand side instead exposes its symbolic term. [Generic ADT arguments](https://github.com/rust-lang/rust/issues/163420) · [Const generics project design](https://blog.rust-lang.org/inside-rust/2026/10/02/generic-const-args-and-you/)

Associated const equality combines structural staging with dynamic dispatch. The example uses `-Znext-solver=globally` and the two declared gates on the December nightly.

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

Two different tile implementations can enter the same blend once their widths agree. The associated const equality preserves each indirect call’s array shape and makes a length mismatch unrepresentable. Stable `Tile<const WIDTH: usize>` permits one concrete type to implement several widths, whereas the associated value follows the selected implementation. `gca_const_items` remains incomplete and works with `gca_min_const_items` at this baseline. [Associated const equality and full const item experiment](https://github.com/rust-lang/rust/issues/151972), [minimal const item experiment](https://github.com/rust-lang/rust/issues/132980).

| [INDEX] | [STAGE]                             | [MECHANISM]                                                                       | [BOUNDARY]                                                                                                            |
| :-----: | :---------------------------------- | :-------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Eligible structural parameter       | `min_adt_const_params`, `ConstParamTy`                                            | Controls the parameter type independently of which generic expressions may construct it                               |
|  [02]   | Symbolic constructor                | `gca_adts` with `gca!(Ctor { field: N })`                                         | Structural matching can reason about the constructor and its symbolic arguments                                       |
|  [03]   | Transparent const item              | `gca_min_const_items`, optionally `generic_const_items` for a templated free item | Define the right-hand side with `gca!(...)` and refer to a symbolic value                                             |
|  [04]   | Opaque const item                   | `gca_const_items`, `gca_min_const_items`, next solver                             | Full const body evaluation can depend on instantiation and introduce post-monomorphization errors                     |
|  [05]   | Macroless spelling                  | `gca_macroless_args` and `gca_macroless_items`                                    | Separate experiments in implicit insertion. They do not add arithmetic to the symbolic grammar                        |
|  [06]   | Alternate incomplete implementation | `generic_const_exprs`                                                             | Uses different machinery and well-formedness obligations for expressions such as `[T; N + 1]`                         |
|  [07]   | Const-capable trait call            | `const_trait_impl` · `impl const Trait for T` · `[const] Trait`                   | Conditional constness constrains calls during CTFE independently of equality of const arguments                       |
|  [08]   | Const propagation                   | `const_try`                                                                       | Permission to use `?` in eligible const contexts still requires the referenced operations to support const evaluation |

## [15]-[FIELD_WITNESSES]

An exclusive phase can change the representation of a packet while carrying its routing sequence forward. Add `type_changing_struct_update` to the decoder's gates.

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

The old `body` and new `body` have different types. Omitting `sequence` moves the same field into the new phase. A fallible transition that consumes part of the input needs a residual representing its remaining ownership. A caller storing both phases can use a sum type.

A method taking `&self` borrows the whole receiver. An inferred closure capture or a function taking `&frame.bytes` can leave `frame.scratch` available. Nightly `view_types` experiments with keeping the base type in the projected borrow. For a struct `Frame` with `bytes` and `scratch`, `&view_projection!(frame.{ bytes })` can return `&view_type!(Frame.{ bytes })` on `f80689d74`. Reading `bytes` through that reference can fail optimized MIR validation. Passing the projection and `&mut frame.scratch` together can reach an internal error in place-conflict analysis. November gated the type macro separately with `view_type_macro`. December uses `view_types` for both wrappers. [December field views](https://github.com/rust-lang/rust/blob/f80689d74e29de2854c17080202a458e0a690646/library/core/src/view.rs) · [View type tracking](https://github.com/rust-lang/rust/issues/155938)

The separate `field_projections` experiment makes a field a type-level witness as in `std::field::field_of!(Frame, bytes)`. An operation generic over `F: Field<Base = Frame>` can project `F::Type` and `F::OFFSET` from the same field identity. This can express a field-directed operation or lens family while retaining the base type. Forming a reference additionally needs alignment, valid storage and permission to borrow the projection. An offset computed for one layout is unsuitable as a persistent wire field identifier. [Field witnesses and supported grammar](https://doc.rust-lang.org/nightly/std/field/macro.field_of.html) · [Field trait](https://doc.rust-lang.org/nightly/std/field/trait.Field.html) · [Field projection tracking](https://github.com/rust-lang/rust/issues/145383)

`type Register = std::pat::pattern_type!(u8 is 0..=31);` describes an experimental restricted scalar type. In December, `accepted @ 0..=31` in a match over ordinary `u8` still binds `accepted` as `u8`. The range guides elimination and does not refine the binding into `Register`. November uses `pattern_type_macro` with `pattern_types`. December places the wrapper under `pattern_types` itself, and `generic_pattern_types` explores bounds that are generic constants. [Pattern type implementation](https://github.com/rust-lang/rust/blob/f80689d74e29de2854c17080202a458e0a690646/library/core/src/pat.rs) · [Pattern type tracking](https://github.com/rust-lang/rust/issues/123646) · [Generic pattern types](https://doc.rust-lang.org/nightly/unstable-book/language-features/generic-pattern-types.html)

### [15.1]-[TYPE_CHANGING_UPDATES]

| [INDEX] | [FORM]                                                                                          | [STRUCTURAL_CONSEQUENCE]                                                                                                                         |
| :-----: | :---------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | [`pub mut(self) field: T`](https://github.com/rust-lang/rust/issues/105077)                     | `mut_restriction` separates public reading from direct mutation. Interior mutability in the field type still supplies its own operations         |
|  [02]   | [`pub impl(crate) trait T`](https://github.com/rust-lang/rust/issues/105077)                    | `impl_restriction` makes a trait bound public while reserving implementation authority                                                           |
|  [03]   | [`Stage { output: transform(input), ..stage }`](https://github.com/rust-lang/rust/issues/86555) | `type_changing_struct_update` preserves omitted fields with compatible types across a transition and requires explicit values for changed fields |
|  [04]   | [`Setting { required, .. }`](https://github.com/rust-lang/rust/issues/132162)                   | `default_field_values` fills omitted fields from their declared const defaults independently of `Default`                                        |
|  [05]   | [`unsafe` fields](https://rust-lang.github.io/rfcs/3458-unsafe-fields.html)                     | `unsafe_fields` makes selected field operations carry an unsafe obligation for an aggregate invariant                                            |
|  [06]   | [`reuse`](https://github.com/rust-lang/rust/issues/118212)                                      | `fn_delegation` forwards implementation. Receiver adaptations still have to preserve the delegate's resource and lifetime contracts              |

## [16]-[ATTRIBUTES_AND_REFLECTION]

### [16.1]-[DECLARATIVE_ATTRIBUTES]

An `attr` rule matches attribute arguments and an item, then replaces the item. A `derive()` rule appends items. Here one attribute declares the runtime choices and generates the selector for a generic correlation kernel.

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

For an iterator of term slices, `segments.map(block.kernel())` selects once, then applies the pointer to each segment. Variant, specialization and selector arm derive from one repetition. The distinct function items coerce to a common pointer because the signature is independent of `N`. A matched type mentioning `N` would fail outside its binder, and zero is invalid for `as_chunks`. The matcher accepts both syntactically. Exact `i128` accumulation of products of two `i16` values preserves the result under regrouping on supported targets. `-Zprint-mono-items` exposes the concrete widths. Inspecting `--emit=llvm-ir` for those widths shows whether each block became unrolled or vectorized.

| [INDEX] | [MECHANISM]                                                               | [EXPANSION_BOUNDARY]                                                                                                                                                        |
| :-----: | :------------------------------------------------------------------------ | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `$e:expr` · `$p:pat_param`                                                | Fragment parsing follows the macro definition’s edition. A forwarded expression is opaque to literal rematching. `tt`, `ident` and `lifetime` have special forwarding rules |
|  [02]   | `$crate` · mixed-site hygiene                                             | Resolve helpers in the defining crate independently of downstream naming. Visibility still applies                                                                          |
|  [03]   | `macro_metavar_expr` · `${count($x)}` · `${index()}`                      | Compute repetition metadata during expansion. Depth determines which sequence is counted or indexed                                                                         |
|  [04]   | `macro_metavar_expr_concat` · `${concat(get_, $field)}`                   | Synthesize an identifier in the expansion. The resulting item is subject to ordinary namespace and coherence rules                                                          |
|  [05]   | `macro_derive` · `derive() (struct $n:ident $fields:tt)`                  | The rule covers a specific declaration grammar. Generics, where clauses and tuple forms need additional patterns or a richer parser                                         |
|  [06]   | `#[proc_macro_attribute]` · `#[proc_macro_derive(Name, attributes(...))]` | Procedural macros can parse rich syntax. Trait selection and type inference occur later. Derive helper attributes supply inert metadata to the derive                       |
|  [07]   | `#[diagnostic::on_unimplemented]` · `#[diagnostic::do_not_recommend]`     | Explain a failed obligation or omit a misleading impl suggestion while keeping the actual solver result                                                                     |
|  [08]   | `#[track_caller]`                                                         | Propagate caller location in the direct call path. A function-pointer coercion uses a shim and loses that caller propagation                                                |
|  [09]   | `#[define_opaque(...)]`                                                   | Designate a defining use of an opaque alias. Separate opaque declarations retain separate type identities                                                                   |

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

On this nightly `TypeId::info` returns a non-exhaustive `TypeKind`. `variants()` counts constructors and `fields(v)` bounds member indices. A struct has variant zero. An out-of-range index here fails constant evaluation at instantiation. `None` denotes unavailable size information. Variant-specific metadata describes a layout without proving which variant a runtime value inhabits. Renaming a field changes the reflected label. A wire protocol needs its own stable identifiers.

A reflected `get_impl_fn_ty` query can also resolve a supported non-generic inherent function by a metadata-provided name. `fn_def_to_fn_ptr` checks its requested pointer type during evaluation. A direct method call can instead use an ordinary compiler-checked path.

- Reflected attributes. `#![register_tool(schema(reflect))]` with `register_tool` and `type_info` opts a tool namespace into `reflected_attrs()`. Raw documentation is available through `docs()`. An attribute string still needs interpretation
- Trait evidence. `const { TypeId::of::<T>().trait_info_of::<dyn Trait>() }` requests implementation metadata for a sized source and a supported object type. Vtable metadata supplies neither valid data nor a borrow. Experimental `core::mem::type_info::of` can produce identities without the ordinary `'static` precondition. Feeding those identities into a registry whose soundness depends on that precondition is invalid

[Attribute grammar · RFC 3697](https://rust-lang.github.io/rfcs/3697-declarative-attribute-macros.html) · [Derive grammar · RFC 3698](https://rust-lang.github.io/rfcs/3698-declarative-derive-macros.html) · [Matcher hygiene](https://doc.rust-lang.org/reference/macros-by-example.html) · [Concatenation](https://doc.rust-lang.org/nightly/unstable-book/language-features/macro-metavar-expr-concat.html) · [Reflection implementation](https://github.com/rust-lang/rust/blob/f80689d74e29de2854c17080202a458e0a690646/library/core/src/mem/type_info.rs) · [Trait metadata](https://github.com/rust-lang/rust/blob/f80689d74e29de2854c17080202a458e0a690646/library/core/src/any.rs#L773-L824)

## [17]-[KERNEL_LOWERING]

### [17.1]-[SHAPE_PRESERVATION]

| [INDEX] | [OPERATION]                                                | [INFORMATION_RETAINED]                                                                                                                                                                  |
| :-----: | :--------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `xs.as_chunks::<N>()` · `array_windows::<N>()`             | Disjoint arrays and remainder versus overlapping borrowed arrays. Both preserve the width at the type level. `N = 0` panics                                                             |
|  [02]   | `slice.get_disjoint_mut([i, j, k])`                        | Establish bounds and non-overlap together and carry the result as an array of exclusive references. Its pairwise overlap cost matters for large batches                                 |
|  [03]   | `slice.select_nth_unstable_by` · `partition_point`         | Selection partitions an unsorted slice without sorting either side. Binary partition search needs an already partitioned predicate. Equal keys require a tie policy if identity matters |
|  [04]   | `Vec::extract_if(range, pred)`                             | Returns removed elements lazily. Dropping the iterator early retains unvisited elements. Its predicate can mutate items even when it keeps them                                         |
|  [05]   | `NonNull::try_cast_aligned::<U>` · `cast_slice(n)`         | The cast establishes alignment. Slice metadata supplies an element count. Allocation extent, initialization and aliasing still need evidence. December source marks both for Rust 1.101 |
|  [06]   | `Alignment::new(n)` · `Alignment::of_val(x)`               | Carry a nonzero power of two. The latter handles dynamically sized values. December source marks the core API for Rust 1.103                                                            |
|  [07]   | `checked_cast::<D>` · `strict_cast::<D>`                   | `integer_casts` selects failure by `Option` or a guaranteed panic when the value cannot be represented. `wrapping_cast` and `saturating_cast` deliberately change out-of-range values   |
|  [08]   | `widen::<D>` · `checked_truncate::<D>`                     | `integer_widen_truncate` encodes the permitted width relation in the trait bound. Selection of a wider destination is a different obligation from checking a particular input           |
|  [09]   | `DropGuard::new(value, cleanup)` · `DropGuard::dismiss(g)` | Stable in Rust 1.100. Dismissal returns the inner value and drops closure captures without invoking cleanup. Expose an explicit completion result when cleanup can fail                 |

### [17.2]-[AUTOMATIC_DIFFERENTIATION]

A floating-point version of a correlation term `product(x, y) = x * y` can use `#[autodiff_forward(dproduct, Dual, Const, Dual)]`. Holding `y` fixed propagates `dx * y` as the output tangent. The integer kernel above has an exact arithmetic contract and does not serve as that primal. For a scalar loss summed over many floating-point samples, reverse mode propagates one output adjoint back to all active samples. Forward mode computes a Jacobian–vector product and reverse computes a vector–Jacobian product with possible saved or recomputed intermediates. `Duplicated` activity supplies shadow storage for mutable aggregates.

The attributes require an Enzyme-enabled toolchain, `-Zautodiff=Enable` and fat LTO. The implementation excludes functions accepting `dyn Trait`. `PrintTA` and `PrintAA` expose type and activity analysis. An output derivative across a discontinuous selector still needs a mathematical policy.

### [17.3]-[CPU_FEATURES]

| [INDEX] | [FORM]                                                                          | [WHAT_CHANGES]                                                                                                                                                                                        |
| :-----: | :------------------------------------------------------------------------------ | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `#[target_feature(enable = "avx2")]`                                            | The annotated function may emit those instructions. A runtime-dispatched path must establish CPU support before entering it. Dispatch once per buffer, with a portable fallback                       |
|  [02]   | `#[cfg(target_feature = "avx2")]`                                               | Compile-time configuration follows the crate target, independently of the feature set of an annotated function                                                                                        |
|  [03]   | [`std::simd`](https://github.com/rust-lang/rust/issues/86656) · `portable_simd` | Lane and mask operations are target-independent. Alignment, tail handling, FP semantics and instruction selection remain separate obligations                                                         |
|  [04]   | `-C target-cpu=…` · `-C target-feature=+…`                                      | Change code generation assumptions across the compilation unit. A generic dispatch fallback cannot repair unsupported instructions already introduced elsewhere                                       |
|  [05]   | `#[loop_match]` · `#[const_continue]`                                           | The `loop_match` experiment permits a known successor in a matching state loop to jump directly to its target arm. This can remove repeated indirect dispatch while retaining state-machine semantics |
|  [06]   | `#[cold]` · `#[inline(never)]`                                                  | Separate execution-frequency information from an inlining request. Cold error construction can be kept out of many generic instances by factoring it into a non-generic operation                     |
|  [07]   | `-C lto=thin` · `-C codegen-units=…`                                            | Cross-unit optimization and partitioning affect inlining visibility, duplicate specializations and build time. Neither supplies an API-level guarantee of fusion                                      |
|  [08]   | `-Zfmt-debug=none`                                                              | Changes the observable formatting of derived debug output. It is a behavioral choice for code-size experiments and can erase useful error detail                                                      |

[Slice operations](https://doc.rust-lang.org/nightly/std/primitive.slice.html) · [NonNull](https://doc.rust-lang.org/nightly/std/ptr/struct.NonNull.html) · [Alignment](https://doc.rust-lang.org/nightly/std/mem/struct.Alignment.html) · [Integer policy definitions](https://github.com/rust-lang/rust/blob/f80689d74e29de2854c17080202a458e0a690646/library/core/src/num/uint_macros.rs#L4306-L4440) · [Autodiff](https://doc.rust-lang.org/nightly/std/autodiff/index.html) · [Compiler options](https://doc.rust-lang.org/nightly/unstable-book/compiler-flags/autodiff.html) · [Target features](https://doc.rust-lang.org/reference/attributes/codegen.html) · [Loop dispatch](https://doc.rust-lang.org/nightly/unstable-book/language-features/loop-match.html) · [Debug formatting](https://doc.rust-lang.org/nightly/unstable-book/compiler-flags/fmt-debug.html)

## [18]-[LIBRARY_BOUNDARIES]

| [INDEX] | [API]                                                                                                                                    | [PRESERVED_DISTINCTION]                                                                                                                                   |
| :-----: | :--------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | [`[T; N]::try_map`](https://github.com/rust-lang/rust/issues/79711) · `array_try_map`                                                    | Success retains `N` outputs. Failure stops construction partway and disposes of the initialized prefix                                                    |
|  [02]   | [`Iterator::next_chunk`](https://github.com/rust-lang/rust/issues/98326) · `iter_next_chunk`                                             | A successful group is an owned array. On shortage the error owns the consumed partial group                                                               |
|  [03]   | [`Iterator::map_windows`](https://github.com/rust-lang/rust/issues/87155) · `iter_map_windows`                                           | Calls a consumer on transient overlapping windows from an arbitrary iterator. Stable slice `array_windows` borrows windows from contiguous source storage |
|  [04]   | [`Iterator::try_collect`](https://github.com/rust-lang/rust/issues/94047) · `iterator_try_collect`                                       | Changes the successful collection while preserving the residual protocol and cursor. The failing item has already been consumed                           |
|  [05]   | [`Iterator::try_reduce`](https://github.com/rust-lang/rust/issues/87053) · `iterator_try_reduce`                                         | An unseeded reduction distinguishes normal exhaustion without an item, normal reduction and short-circuiting                                              |
|  [06]   | [`OnceLock::get_or_try_init`](https://doc.rust-lang.org/nightly/std/sync/struct.OnceLock.html#method.get_or_try_init) · `once_cell_try`  | Failure leaves the cell uninitialized, so a retry can re-execute any external effect performed by its initializer                                         |
|  [07]   | [`Result::is_ok_or` and `is_err_or`](https://github.com/rust-lang/rust/issues/166740) · `is_ok_err_or`                                   | The first accepts every success and delegates acceptance of errors to a predicate. The second reverses the roles                                          |
|  [08]   | [`Vec::repeat` and `repeat_in`](https://github.com/rust-lang/rust/issues/164215) · `vec_repeat`                                          | Repeat one value into owned elements, with explicit allocator selection in the second form                                                                |
|  [09]   | [`u32::from_ascii_bytes` and `from_ascii_bytes_radix`](https://doc.rust-lang.org/nightly/std/primitive.u32.html#method.from_ascii_bytes) | The December source marks runtime calls for Rust 1.103 after `int_from_ascii`, with separate const gating                                                 |

The language team's variadic generics discussions explore where tuple packs can be bound, expanded and constrained. They remain design work at this baseline. Fixed-arity tuple implementations generated by repetition and recursive products with index witnesses express different stable choices. Arity generation preserves flat tuple layout and needs an implementation per arity. Recursive products can induct over length through trait selection and choose nested storage. A stabilization of C variadic definitions would govern a separate ABI and argument protocol. [Variadic generics design notes](https://github.com/rust-lang/lang-team/blob/main/src/design_notes/variadic_generics.md) · [October 2026 use-case survey](https://blog.rust-lang.org/inside-rust/2026/10/27/variadic-generics-micro-survey-results/) · [C variadic RFC](https://rust-lang.github.io/rfcs/2137-variadic.html)
