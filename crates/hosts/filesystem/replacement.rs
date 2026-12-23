use std::fs::Permissions;
use std::io::{self, Read};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{self, Path};

use atomic_write_file::{AtomicWriteFile, unix};

use crate::directories;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn stage(file: &Path, mode: u32) -> io::Result<AtomicWriteFile> {
    let file = path::absolute(file)?;
    directories::create(file.parent().unwrap_or(&file))?;
    unix::OpenOptionsExt::preserve_mode(&mut AtomicWriteFile::options(), false).mode(mode).open(&file)
}

pub fn replace(file: &Path, mode: u32, mut source: impl Read) -> io::Result<()> {
    let mut staged = stage(file, mode)?;
    io::copy(&mut source, &mut staged)?;
    staged.set_permissions(Permissions::from_mode(mode))?;
    staged.commit()
}
