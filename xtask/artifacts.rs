use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use atomic_write_file::AtomicWriteFile;
use nonempty_collections::NEVec;

use crate::errors::Failure;

pub(crate) struct Edit {
    path: PathBuf,
    before: Option<Vec<u8>>,
    after: Option<Vec<u8>>,
}

impl Edit {
    pub(crate) fn replace(path: PathBuf, before: Option<Vec<u8>>, after: String) -> Option<Self> {
        (before.as_deref() != Some(after.as_bytes())).then(|| Self { path, before, after: Some(after.into_bytes()) })
    }

    pub(crate) const fn remove(path: PathBuf, before: Vec<u8>) -> Self { Self { path, before: Some(before), after: None } }

    fn report(&self, root: &Path, out: &mut impl Write) -> io::Result<()> {
        let action = match (&self.before, &self.after) {
            (None, _) => "create",
            (Some(_), Some(_)) => "update",
            (Some(_), None) => "remove",
        };
        writeln!(out, "{action} {}", self.path.strip_prefix(root).unwrap_or(&self.path).display())
    }

    fn change(&self, before: Option<&[u8]>, after: Option<&[u8]>) -> Result<bool, Failure> {
        match read(&self.path)?.as_deref() {
            held if held == after => Ok(false),
            held if held == before => match after {
                Some(bytes) => write(&self.path, bytes).map(|()| true),
                None => self.remove_current(),
            },
            _ => Err(Failure::Changed { path: self.path.clone() }),
        }
    }

    fn remove_current(&self) -> Result<bool, Failure> {
        let path = &self.path;
        match fs_err::symlink_metadata(path) {
            Ok(held) if held.is_file() && held.permissions().mode() & 0o111 == 0 && fs_err::canonicalize(path)? == *path => {
                fs_err::remove_file(path)?;
                Ok(true)
            }
            Err(absent) if absent.kind() == ErrorKind::NotFound => Ok(false),
            Err(source) => Err(source.into()),
            Ok(_) => Err(Failure::Changed { path: path.clone() }),
        }
    }
}

pub(crate) fn publish(root: &Path, edits: &[Edit], preview: bool, finish: Option<(&str, fn(&Path) -> Result<(), Failure>)>) -> Result<(), Failure> {
    if preview {
        let mut out = io::stdout().lock();
        edits.iter().try_for_each(|edit| edit.report(root, &mut out))?;
        finish.map(|(description, _)| writeln!(out, "{description}")).transpose()?;
        return Ok(());
    }
    let mut applied = Vec::new();
    let result = edits.iter().try_for_each(|edit| {
        if edit.change(edit.before.as_deref(), edit.after.as_deref())? {
            applied.push(edit);
        }
        Ok(())
    });
    result.and_then(|()| finish.map_or(Ok(()), |(_, run)| run(root))).map_err(|primary| {
        let failures = applied.into_iter().rev().filter_map(|edit| edit.change(edit.after.as_deref(), edit.before.as_deref()).err()).collect();
        match NEVec::try_from_vec(failures) {
            Some(rollback) => Failure::Rollback { primary: Box::new(primary), rollback },
            None => primary,
        }
    })
}

pub(crate) fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs_err::read(path) {
        Err(absent) if absent.kind() == ErrorKind::NotFound => Ok(None),
        read => read.map(Some),
    }
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), Failure> {
    fs_err::create_dir_all(path.with_file_name(""))?;
    let error = |source| Failure::Write { path: path.to_owned(), source };
    let mut file = AtomicWriteFile::open(path).map_err(error)?;
    file.write_all(bytes).map_err(error)?;
    file.commit().map_err(error)
}
