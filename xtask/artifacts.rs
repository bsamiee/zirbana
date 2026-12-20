use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use atomic_write_file::AtomicWriteFile;
use ignore::WalkBuilder;

use crate::error::XtaskError;

pub(crate) fn replace(path: &Path, text: &str) -> io::Result<()> {
    match fs_err::read(path) {
        Ok(bytes) if bytes == text.as_bytes() => return Ok(()),
        Ok(_) => Ok(()),
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => fs_err::create_dir_all(path.with_file_name("")),
        Err(error) => Err(error),
    }?;
    let mut staged = AtomicWriteFile::open(path)?;
    staged.write_all(text.as_bytes())?;
    staged.commit()
}

pub(crate) fn publish<'a>(files: &BTreeMap<PathBuf, String>, roots: impl IntoIterator<Item = (PathBuf, &'a str, &'a str)>) -> Result<(), XtaskError> {
    files.iter().try_for_each(|(path, text)| replace(path, text))?;
    roots.into_iter().try_for_each(|(folder, extension, marker)| {
        let header = format!("{marker} --- [DECLARATIONS]");
        WalkBuilder::new(folder).build().try_for_each(|entry| {
            let entry = entry?;
            let path = entry.path();
            match entry.file_type() {
                Some(kind) if kind.is_file() && path.extension().is_some_and(|suffix| suffix == extension) && !files.contains_key(path) && fs_err::read(path)?.starts_with(header.as_bytes()) =>
                    fs_err::remove_file(path).map_err(XtaskError::from),
                _ => Ok(()),
            }
        })
    })
}
