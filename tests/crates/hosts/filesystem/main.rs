#![feature(default_field_values)]

use std::{io, thread};

use tempfile::TempDir;

// --- [MODULES] -------------------------------------------------------------------------

mod cache;
mod downloads;
mod locks;
mod ownership;
mod replacement;

// --- [FIXTURES] ------------------------------------------------------------------------

fn folder_in_memory() -> io::Result<TempDir> {
    cfg_select! {
        target_os = "linux" => TempDir::new_in("/dev/shm"),
        _ => TempDir::new(),
    }
}

fn observe<E: From<io::Error> + Send>(work: impl FnOnce() -> Result<(), E> + Send, read: impl Fn() -> io::Result<()>) -> Result<(), E> {
    thread::scope(|scope| {
        let worker = scope.spawn(work);
        while !worker.is_finished() {
            read()?;
        }
        worker.join().map_err(|_| io::Error::other("worker thread panicked"))?
    })
}
