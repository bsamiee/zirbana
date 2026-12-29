#![feature(default_field_values)]

use std::{io, thread};

// --- [MODULES] -------------------------------------------------------------------------

mod cache;
mod downloads;
mod locks;
mod replacement;

// --- [FIXTURES] ------------------------------------------------------------------------

fn observe<E: From<io::Error> + Send>(work: impl FnOnce() -> Result<(), E> + Send, read: impl Fn() -> io::Result<()>) -> Result<(), E> {
    thread::scope(|scope| {
        let worker = scope.spawn(work);
        while !worker.is_finished() {
            read()?;
        }
        worker.join().map_err(|_| io::Error::other("worker thread panicked"))?
    })
}
