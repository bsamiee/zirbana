use std::io;
use std::path::Path;

use toml_edit::Value;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn write(path: &Path, source: &str) -> io::Result<()> {
    zirbana_filesystem::replace(path, 0o644, source.as_bytes()).map_err(|error| io::Error::new(error.kind(), format!("write {}: {error}", path.display())))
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
