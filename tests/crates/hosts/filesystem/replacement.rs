use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use tempfile::TempDir;
use zirbana_filesystem::{replace, replacement};

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_replacement_appears_whole_with_its_mode_and_an_abandoned_one_never_does() -> io::Result<()> {
    let folder = TempDir::new()?;
    let file = folder.path().join("keys/app.key");
    replace(&file, 0o600, b"first".as_slice())?;
    let mut reader = fs_err::File::open(&file)?;
    let mut abandoned = replacement::stage(&file, 0o600)?;
    io::Write::write_all(&mut abandoned, b"half")?;
    drop(abandoned);
    assert_eq!(fs_err::read(&file)?, b"first");
    replace(&file, 0o640, b"second".as_slice())?;
    assert_eq!((io::read_to_string(&mut reader)?.as_str(), fs_err::read(&file)?.as_slice()), ("first", b"second".as_slice()), "a reader keeps the file it opened");
    assert_eq!(fs_err::metadata(&file)?.permissions().mode() & 0o777, 0o640);
    assert_eq!(fs_err::read_dir(folder.path().join("keys"))?.count(), 1, "no staged file stays");
    Ok(())
}

#[test]
fn a_copy_outlives_its_source_and_puts_back_files_links_folders_and_absence() -> io::Result<()> {
    let folder = TempDir::new()?;
    let at = |path: &str| folder.path().join(path);
    replace(&at("live/bin/tool"), 0o750, b"first".as_slice())?;
    replacement::link(Path::new("bin/tool"), &at("live/current"))?;
    fs_err::set_permissions(at("live/bin"), Permissions::from_mode(0o700))?;
    replacement::copy(&at("live"), &at("kept/0"))?;
    replacement::copy(&at("missing"), &at("kept/1"))?;
    replace(&at("live/bin/tool"), 0o755, b"second".as_slice())?;
    replacement::link(Path::new("bin/other"), &at("live/current"))?;
    replace(&at("missing"), 0o644, b"new".as_slice())?;
    replacement::copy(&at("kept/0"), &at("live"))?;
    replacement::copy(&at("kept/1"), &at("missing"))?;
    replacement::remove(&at("kept"))?;
    replacement::remove(&at("kept"))?;
    assert_eq!((fs_err::read(at("live/bin/tool"))?.as_slice(), fs_err::read_link(at("live/current"))?.as_path()), (b"first".as_slice(), Path::new("bin/tool")));
    let modes = ["live/bin/tool", "live/bin"].map(|path| fs_err::metadata(at(path)).map(|held| held.permissions().mode() & 0o777));
    assert_eq!(modes.into_iter().collect::<io::Result<Vec<_>>>()?, [0o750, 0o700]);
    assert!(!fs_err::exists(at("missing"))? && !fs_err::exists(at("kept"))?);
    assert_eq!(fs_err::read_dir(at("live"))?.count(), 2, "no staged link stays");
    Ok(())
}
