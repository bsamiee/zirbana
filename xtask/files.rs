use std::io::{self, Write};
use std::path::Path;

use atomic_write_file::AtomicWriteFile;
use toml_edit::Value;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn write(path: &Path, source: &str) -> io::Result<()> {
    path.parent().map(fs_err::create_dir_all).transpose()?;
    let context = |error: io::Error| io::Error::new(error.kind(), format!("write {}: {error}", path.display()));
    let mut staged = AtomicWriteFile::open(path).map_err(context)?;
    staged.write_all(source.as_bytes()).map_err(context)?;
    staged.commit().map_err(context)
}

pub(crate) fn substitute(setting: &mut Value, text: &str) -> bool {
    (setting.as_str() != Some(text))
        .then(|| {
            let mut next = Value::from(text);
            next.decor_mut().clone_from(setting.decor());
            *setting = next;
        })
        .is_some()
}
