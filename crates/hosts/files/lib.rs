use std::fs::Permissions;
use std::io::{self, Read};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{self, Path};

use atomic_write_file::{AtomicWriteFile, unix};

pub fn create_dir_all(folder: &Path) -> io::Result<()> {
    let folder = path::absolute(folder)?;
    let missing = folder.ancestors().map(fs_err::exists).take_while(|held| !matches!(held, Ok(true))).try_fold(0, |count, held| held.map(|_| count + 1))?;
    fs_err::create_dir_all(&folder)?;
    folder.ancestors().skip(1).take(missing).try_for_each(|parent| fs_err::File::open(parent)?.sync_all())
}

pub fn stage(file: &Path, mode: u32) -> io::Result<AtomicWriteFile> {
    let file = path::absolute(file)?;
    create_dir_all(file.parent().unwrap_or(&file))?;
    unix::OpenOptionsExt::preserve_mode(&mut AtomicWriteFile::options(), false).mode(mode).open(&file)
}

pub fn replace(file: &Path, mode: u32, mut source: impl Read) -> io::Result<()> {
    let mut staged = stage(file, mode)?;
    io::copy(&mut source, &mut staged)?;
    staged.set_permissions(Permissions::from_mode(mode))?;
    staged.commit()
}
