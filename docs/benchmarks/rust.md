# [RUST_BENCHMARKS]

Measure the public operation a caller uses. Choose the input distribution, the cost to measure and the implementation change that could affect it.

## [01]-[WORKLOAD]

Separate construction from reuse where callers do both. A caller searching one buffer pays for construction and search. A caller searching many buffers with one searcher pays for construction once. Use the same corpus in both cases to expose changes in either cost. [memchr benchmarks](https://github.com/BurntSushi/memchr#why-is-the-standard-librarys-substring-search-so-much-slower)

Reset destructive inputs to the same logical state for every call. When a caller keeps a cache or reuses capacity, measure a fixed sequence of calls from the same starting state. The Rust compiler suite separates full builds, unchanged incremental builds and incremental builds after a specified patch. Each iteration starts from a fresh copy of the prepared directory. [Rust compiler benchmark collector](https://github.com/rust-lang/rustc-perf/blob/main/collector/src/compile/benchmark/mod.rs)

Build the workload as runtime data and pass operands through `std::hint::black_box` at the measured call. Return the output to the runner's sink. Realize a lazy value as far as the caller does, such as traversing an iterator or collecting a stream. The optimization barrier is best effort and belongs at the harness boundary. [Rust nightly `black_box`](https://doc.rust-lang.org/nightly/std/hint/fn.black_box.html)

## [02]-[MEASURED_REGION]

Choose Criterion's timing loop from the input and output lifetimes. [Criterion `Bencher`](https://docs.rs/criterion/latest/criterion/struct.Bencher.html)

| [INDEX] | [MEASURED_WORK]                                   | [TIMING_LOOP]          |
| :-----: | :------------------------------------------------ | :--------------------- |
|  [01]   | Call including result destruction                 | `iter`                 |
|  [02]   | Call with costly result destruction deferred      | `iter_with_large_drop` |
|  [03]   | Call consuming a fresh input                      | `iter_batched`         |
|  [04]   | Call borrowing a fresh input                      | `iter_batched_ref`     |
|  [05]   | Cross-process operation or custom timing interval | `iter_custom`          |

Both batched loops construct inputs before timing and drop returned outputs afterward. A consuming operation pays for any input it drops during the call. The borrowing loop releases its inputs after timing.

Batches keep fixtures or outputs live together. Choose a batch size that preserves the caller's working set and cache behavior. Use `BatchSize::PerIteration` when each fixture holds a scarce resource. [Criterion `BatchSize`](https://docs.rs/criterion/latest/criterion/enum.BatchSize.html)

For async work, reuse the runtime when callers reuse it and measure through the awaited result. Keep task completion and result consumption inside the interval when the caller pays for them. Criterion's async batched methods take a callback returning one fixed future type. Pass owned setup through `AsyncBencher::iter_batched` for a future that owns its input. To borrow mutable input across suspension, put both the fixture and the timed loop inside the future passed to `iter_custom`. [Criterion `AsyncBencher`](https://docs.rs/criterion/latest/criterion/struct.AsyncBencher.html)

## [03]-[METRICS]

Measure native elapsed time for latency, parallel speedup and subprocess work. Reproduce the production Cargo profile, resolved features, target CPU and code generation settings. Keep them fixed between revisions except for the setting under study. [Cargo profiles](https://doc.rust-lang.org/nightly/cargo/reference/profiles.html) · [rustc code generation options](https://doc.rust-lang.org/nightly/rustc/codegen-options/index.html)

Use hardware events to explain a time change, such as cache misses after a layout change. Record event scope and CPU model. A thread counter measures the thread it attaches to. Include the workers and processes that perform the operation. [Linux `perf_event_open`](https://man7.org/linux/man-pages/man2/perf_event_open.2.html)

Use Callgrind instruction counts to detect added CPU work on a stable single-threaded path. Compare Callgrind runs with the same build configuration. Keep input preparation and result destruction outside the count with Gungraun's setup and teardown functions. [Callgrind manual](https://valgrind.org/docs/manual/cl-manual.html) · [Gungraun library benchmarks](https://docs.rs/gungraun/latest/gungraun/attr.library_benchmark.html)

State the allocator and scope with an allocation count. A global counter observes calls that reach the instrumented allocator. An optimized build can eliminate or merge allocations, and a whole-process count can include neighboring work. [Rust nightly `GlobalAlloc`](https://doc.rust-lang.org/nightly/std/alloc/trait.GlobalAlloc.html)
