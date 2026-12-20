use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use atomic_write_file::{AtomicWriteFile, unix};

pub(crate) fn write(path: &Path, contents: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        fs_err::create_dir_all(parent)?;
    }
    let mut file = unix::OpenOptionsExt::preserve_mode(&mut AtomicWriteFile::options(), false).mode(0o600).open(path)?;
    file.write_all(contents)?;
    file.commit()
}
