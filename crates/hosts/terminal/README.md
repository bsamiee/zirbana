# Terminal input and output

`zirbana-terminal` provides cancellable asynchronous standard streams and scoped terminal modes on Unix.

## Use in a Rust project

Add `zirbana-terminal` to the Cargo dependencies and use the nightly Rust toolchain selected in the repository. Open a `Terminal` inside a Tokio runtime. `Terminal::open` returns `None` when standard input or output is redirected away from a terminal. Use `Terminal::open_on` to supply your own descriptors.

Use `Terminal::raw` for interactive input and `Terminal::size` or `Terminal::resized` for window dimensions. Keep the terminal handle for the interaction's lifetime. Dropping the last raw-mode lease restores the original settings. Use `streams::reader` and `streams::writer` to relay asynchronous streams on borrowed file descriptors. Dropping the last adapter in a descriptor group restores the nonblocking flag acquired for that group. Regular files and devices that do not support readiness use Tokio file I/O, where an in-flight blocking operation may finish after cancellation.
