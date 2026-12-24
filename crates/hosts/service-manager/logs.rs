use core::num::NonZero;
use std::collections::BTreeMap;
use std::io::{self, ErrorKind};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use nonempty_collections::NEVec;
use tokio::task::spawn_blocking;
use validated::Validated;
use zirbana_machine::files::Entry;

use crate::errors::ServiceError;
use crate::manager::{Manager, ServiceManager};
use crate::service::{FileKind, grouped};
use crate::supervision::{Logs, Scope};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceManager {
    pub async fn rotate_logs(&self, prefix: &str, scope: Scope) -> Result<(), NEVec<ServiceError>> {
        if self.manager == Manager::Systemd {
            return Ok(());
        }
        let mut limits = BTreeMap::<String, Logs>::new();
        for (path, entry) in self.read_units(scope, prefix).await? {
            match (path.file_stem().and_then(|name| name.to_str()), FileKind::of(&path), entry) {
                (Some(name), Some(FileKind::PropertyList), _) => drop(limits.entry(name.to_owned()).or_default()),
                (Some(name), Some(FileKind::Logs), Entry::File(bytes)) => {
                    let stated = self.machine.decode(&path.display().to_string(), &bytes).map_err(ServiceError::from)?;
                    limits.insert(name.to_owned(), stated);
                }
                _ => (),
            }
        }
        let (folder, prefix) = (self.folders(scope).logs.clone(), prefix.to_owned());
        let rotating = spawn_blocking(move || {
            let owned = generations(&folder).map_err(ServiceError::from)?.into_iter().filter(|(name, _)| name.starts_with(&prefix));
            let settled = owned.map(|(name, files)| match limits.get(&name) {
                Some(limits) => limits.settle(&files),
                None => files.values().try_for_each(|file| ignore_missing(fs_err::remove_file(file))),
            });
            settled.map(|settled| settled.map_err(ServiceError::from)).collect::<Validated<(), _>>().ok()
        });
        rotating.await.map_err(io::Error::from).map_err(ServiceError::from)?
    }
}

impl Logs {
    pub fn rotate(&self, log: &Path) -> io::Result<()> {
        let (Some(folder), Some(name)) = (log.parent(), log.file_stem().and_then(|name| name.to_str())) else { return Err(ErrorKind::InvalidFilename.into()) };
        generations(folder)?.get(name).map_or(Ok(()), |files| self.settle(files))
    }

    fn settle(&self, files: &BTreeMap<u32, PathBuf>) -> io::Result<()> {
        let kept = self.max_files.get();
        files.range(kept..).try_for_each(|(_, file)| ignore_missing(fs_err::remove_file(file)))?;
        let Some(live) = files.get(&0) else { return Ok(()) };
        if fs_err::metadata(live)?.len() <= self.max_size.get() {
            return Ok(());
        }
        let archive = |generation: u32| live.with_added_extension(generation.to_string());
        files.iter().rev().filter(|&(generation, _)| (1..kept - 1).contains(generation)).try_for_each(|(&generation, file)| ignore_missing(fs_err::rename(file, archive(generation + 1))))?;
        let mut open = fs_err::OpenOptions::new().read(true).write(true).open(live)?;
        if kept > 1 {
            zirbana_filesystem::replace(&archive(1), open.metadata()?.permissions().mode() & 0o777, &mut open)?;
        }
        open.set_len(0)
    }
}

fn generations(folder: &Path) -> io::Result<BTreeMap<String, BTreeMap<u32, PathBuf>>> {
    let files = match fs_err::read_dir(folder) {
        Err(absent) if absent.kind() == ErrorKind::NotFound => return Ok(BTreeMap::new()),
        files => files?.map(|file| file.map(|file| file.path())).collect::<io::Result<Vec<_>>>()?,
    };
    let numbered = files.into_iter().filter_map(|file| {
        let (name, suffix) = file.file_name()?.to_str()?.rsplit_once(".log")?;
        let generation = match suffix.strip_prefix('.') {
            Some(digits) => digits.parse::<NonZero<u32>>().ok().filter(|number| number.to_string() == digits)?.get(),
            None => suffix.is_empty().then_some(0)?,
        };
        Some((name.to_owned(), [(generation, file.clone())]))
    });
    Ok(grouped(numbered))
}

fn ignore_missing(removal: io::Result<()>) -> io::Result<()> { removal.or_else(|error| (error.kind() == ErrorKind::NotFound).ok_or(error)) }
