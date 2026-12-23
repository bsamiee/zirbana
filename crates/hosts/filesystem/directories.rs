use std::path::{self, Path};
use std::{fs, io};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn create(folder: &Path) -> io::Result<()> {
    let folder = path::absolute(folder)?;
    let missing = folder.ancestors().map(fs_err::exists).take_while(|held| !matches!(held, Ok(true))).try_fold(0, |count, held| held.map(|_| count + 1))?;
    fs_err::create_dir_all(&folder)?;
    folder.ancestors().skip(1).take(missing).try_for_each(sync)
}

pub(crate) fn sync(folder: &Path) -> io::Result<()> { fs_err::File::open(folder).map(fs::File::from)?.sync_all() }
