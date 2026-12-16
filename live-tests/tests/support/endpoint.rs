use core::num::NonZero;
use std::path::PathBuf;
use std::{env, io, thread};

use sysinfo::{MemoryRefreshKind, RefreshKind, System};
use zirbana_deployment::locked;
use zirbana_docker::{Guest, carried, endpoint, file, guest, observe_guest, prepared};
use zirbana_document::{Docker, Os, SYSTEM};
use zirbana_plan::{EngineHome, Own, kept};

// --- [CONSTANTS] -----------------------------------------------------------------------

// --- [OPERATIONS] ----------------------------------------------------------------------

#[expect(clippy::disallowed_methods, reason = "The engine's guest lives under the user's home and starts under the `PATH` the engine reads, which no argument of a test carries")]
pub(crate) async fn guested() -> io::Result<PathBuf> {
    let home = env::home_dir().ok_or_else(|| io::Error::other("no home holds the engine's folder"))?;
    futures::future::OptionFuture::from(matches!(SYSTEM, Os::Macos).then(async || {
        let path = env::var_os("PATH").ok_or_else(|| io::Error::other("no `PATH` names the programs the guest's steps run"))?;
        let _lock = locked(kept(EngineHome::User(&home), Own::GuestLock), fs_err::File::lock).await.map_err(io::Error::other)?;
        let sizes = Docker::default();
        let listed = observe_guest(&home, &path).await.map_err(io::Error::other)?;
        let planned = guest(&sizes, &fs_err::tokio::canonicalize(&home).await?, listed.as_deref(), true).map_err(io::Error::other)?;
        let changing = planned.filter(|planned| !matches!(planned, Guest::Made { running: true, edits: None }));
        futures::future::OptionFuture::from(changing.map(async |transition| {
            let ram = System::new_with_specifics(RefreshKind::nothing().with_memory(MemoryRefreshKind::nothing().with_ram())).map_err(io::Error::other)?.total_memory();
            let memory = NonZero::new(ram).ok_or_else(|| io::Error::other("this computer reads no memory"))?;
            let script = prepared(&home).await.map_err(|failures| io::Error::other(format!("the guest's programs were not installed: {failures:?}")))?;
            carried(&transition, &file(&sizes, thread::available_parallelism()?, memory, &script), &home, &path).await.map_err(io::Error::other)?;
            io::Result::Ok(())
        }))
        .await
        .transpose()?;
        io::Result::Ok(())
    }))
    .await
    .transpose()?;
    Ok(endpoint(SYSTEM, EngineHome::User(&home)))
}
