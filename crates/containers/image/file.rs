use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{self, Path};

use atomic_write_file::{AtomicWriteFile, unix};

pub(crate) fn replace(path: &Path, mode: u32, bytes: &[u8]) -> io::Result<()> {
    let path = path::absolute(path)?;
    let parent = path.parent().unwrap_or(&path);
    fs_err::create_dir_all(parent)?;
    let mut staged = unix::OpenOptionsExt::preserve_mode(&mut AtomicWriteFile::options(), false).mode(mode).open(&path)?;
    staged.write_all(bytes)?;
    staged.set_permissions(std::fs::Permissions::from_mode(mode))?;
    staged.commit()
}
