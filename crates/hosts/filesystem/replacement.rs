use std::fs::Permissions;
use std::io::{self, Read};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{self, Path};

use atomic_write_file::{AtomicWriteFile, unix};
use fs_err::os::unix::fs::symlink;

use crate::{directories, existing};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FILES]

pub fn stage(file: &Path, mode: u32) -> io::Result<AtomicWriteFile> { open(file, mode, true) }

pub fn replace(file: &Path, mode: u32, source: impl Read) -> io::Result<()> { write(stage(file, mode)?, mode, source) }

pub fn create(file: &Path, mode: u32, source: impl Read) -> io::Result<()> { write(open(file, mode, false)?, mode, source) }

fn open(file: &Path, mode: u32, keeps_owner: bool) -> io::Result<AtomicWriteFile> {
    let file = path::absolute(file)?;
    directories::create(parent(&file))?;
    let mut options = AtomicWriteFile::options();
    unix::OpenOptionsExt::try_preserve_owner(unix::OpenOptionsExt::preserve_mode(&mut options, false), keeps_owner).mode(mode).open(&file)
}

fn write(mut staged: AtomicWriteFile, mode: u32, mut source: impl Read) -> io::Result<()> {
    io::copy(&mut source, &mut staged)?;
    staged.set_permissions(Permissions::from_mode(mode))?;
    staged.commit()
}

// --- [ENTRIES]

pub fn link(target: &Path, path: &Path) -> io::Result<()> {
    let path = path::absolute(path)?;
    directories::create(parent(&path))?;
    let staged = tempfile::Builder::new().make_in(parent(&path), |staged| symlink(target, staged))?;
    staged.into_temp_path().persist(&path)?;
    directories::sync(parent(&path))
}

pub fn copy(source: &Path, path: &Path) -> io::Result<()> {
    remove(path)?;
    if existing(fs_err::symlink_metadata(source))?.is_none() {
        return Ok(());
    }
    let path = path::absolute(path)?;
    directories::create(parent(&path))?;
    duplicate(source, &path)?;
    directories::sync(parent(&path))
}

pub fn remove(path: &Path) -> io::Result<()> {
    let path = path::absolute(path)?;
    let Some(held) = existing(fs_err::symlink_metadata(&path))? else { return Ok(()) };
    if held.is_dir() { fs_err::remove_dir_all(&path) } else { fs_err::remove_file(&path) }?;
    directories::sync(parent(&path))
}

fn duplicate(source: &Path, path: &Path) -> io::Result<()> {
    let held = fs_err::symlink_metadata(source)?;
    if held.is_dir() {
        fs_err::create_dir(path)?;
        fs_err::read_dir(source)?.try_for_each(|entry| entry.and_then(|entry| duplicate(&entry.path(), &path.join(entry.file_name()))))?;
        fs_err::set_permissions(path, held.permissions())?;
        return directories::sync(path);
    }
    fs_err::hard_link(source, path).or_else(|_| {
        if held.is_symlink() {
            return symlink(fs_err::read_link(source)?, path);
        }
        fs_err::copy(source, path)?;
        directories::sync(path)
    })
}

fn parent(path: &Path) -> &Path { path.parent().unwrap_or(path) }
