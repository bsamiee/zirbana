use std::io::{self, ErrorKind, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{self, Path};

use flate2::bufread::GzDecoder;
use tar::Archive;
use tempfile::TempDir;

use crate::directories;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
#[must_use]
pub(crate) struct Unpacked {
    staged: TempDir,
}

impl Unpacked {
    pub(crate) fn read(archive: impl Read, beside: &Path) -> io::Result<Self> {
        let beside = path::absolute(beside)?;
        directories::create(&beside)?;
        let staged = tempfile::tempdir_in(&beside)?;
        Archive::new(GzDecoder::new(io::BufReader::new(archive))).unpack(staged.path())?;
        Ok(Self { staged })
    }

    pub(crate) fn has_executable(&self, member: &Path) -> io::Result<bool> {
        match fs_err::metadata(self.staged.path().join(member)) {
            Ok(found) => Ok(found.is_file() && found.permissions().mode() & 0o111 != 0),
            Err(absent) if absent.kind() == ErrorKind::NotFound => Ok(false),
            Err(source) => Err(source),
        }
    }

    pub(crate) fn place(self, root: &Path) -> io::Result<()> { place(self.staged.path(), root) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn place(source: &Path, destination: &Path) -> io::Result<()> {
    fs_err::create_dir_all(destination)?;
    for item in fs_err::read_dir(source)? {
        let item = item?;
        let target = destination.join(item.file_name());
        match item.file_type()? {
            entry if entry.is_dir() => place(&item.path(), &target)?,
            entry => {
                if entry.is_file() {
                    fs_err::File::open(item.path())?.sync_all()?;
                }
                fs_err::rename(item.path(), target)?;
            }
        }
    }
    directories::sync(destination)
}
