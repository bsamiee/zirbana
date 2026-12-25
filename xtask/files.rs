use std::io;
use std::path::Path;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn write(path: &Path, source: &str) -> io::Result<()> { fs_err::write(path, source) }
