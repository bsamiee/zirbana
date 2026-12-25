use std::fs::Permissions;
use std::io::{self, ErrorKind};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use tempfile::TempDir;
use zirbana_filesystem::replace;
use zirbana_filesystem::replacement::{Content, Placement, Taken, place, publish, stage};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn names(folder: &Path) -> io::Result<Vec<String>> {
    let mut names = fs_err::read_dir(folder)?.map(|entry| entry.map(|entry| entry.file_name().display().to_string())).collect::<io::Result<Vec<_>>>()?;
    names.sort();
    Ok(names)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_replacement_appears_whole_with_its_mode_and_an_abandoned_one_never_does() -> io::Result<()> {
    let folder = TempDir::new()?;
    let file = folder.path().join("keys/app.key");
    replace(&file, 0o600, b"first".as_slice())?;
    let mut reader = fs_err::File::open(&file)?;
    let mut abandoned = stage(&file, 0o600)?;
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
    let put = |path: &str, content: Content| Placement { path: at(path), content };
    let file = |bytes: &[u8], mode| Content::File { bytes: bytes.to_vec(), mode };
    place([put("live/bin/tool", file(b"first", 0o750)), put("live/current", Content::Link("bin/tool".into()))])?;
    fs_err::set_permissions(at("live/bin"), Permissions::from_mode(0o700))?;
    place([put("kept/0", Content::Copy(at("live"))), put("kept/1", Content::Copy(at("missing")))])?;
    place([put("live/bin/tool", file(b"second", 0o755)), put("live/current", Content::Link("bin/other".into())), put("missing", file(b"new", 0o644))])?;
    place([put("live", Content::Copy(at("kept/0"))), put("missing", Content::Copy(at("kept/1")))])?;
    place([put("kept", Content::Absent), put("live/current", Content::Copy(at("live/current")))])?;
    place([put("kept", Content::Absent)])?;
    assert_eq!((fs_err::read(at("live/bin/tool"))?.as_slice(), fs_err::read_link(at("live/current"))?.as_path()), (b"first".as_slice(), Path::new("bin/tool")));
    let modes = ["live/bin/tool", "live/bin"].map(|path| fs_err::metadata(at(path)).map(|held| held.permissions().mode() & 0o777));
    assert_eq!(modes.into_iter().collect::<io::Result<Vec<_>>>()?, [0o750, 0o700]);
    assert_eq!(names(folder.path())?, ["live"], "nothing staged stays");
    assert_eq!(names(&at("live"))?, ["bin", "current"], "nothing staged stays");
    Ok(())
}

#[test]
fn a_batch_reads_what_was_there_before_it_and_a_refused_one_changes_nothing() -> io::Result<()> {
    let folder = TempDir::new()?;
    let at = |path: &str| folder.path().join(path);
    let put = |path: &str, content: Content| Placement { path: at(path), content };
    let file = |bytes: &[u8]| Content::File { bytes: bytes.to_vec(), mode: 0o644 };
    place([put("a", file(b"a")), put("b/old", file(b"b")), put("b/older", file(b"b"))])?;
    let refused = |batch: [Placement; 2]| place(batch).map_err(|error| error.kind());
    assert_eq!(refused([put("b", Content::Absent), put("a/inside", file(b"new"))]), Err(ErrorKind::AlreadyExists), "a file holds no other");
    for content in [file(b"new"), Content::Link("a".into())] {
        assert_eq!(refused([put("a", Content::Absent), put("b", content)]), Err(ErrorKind::IsADirectory), "only a copy or absence takes the place of a folder");
    }
    for unnamed in ["/", ".", "b/.."] {
        assert_eq!(refused([put("a", Content::Absent), Placement { path: unnamed.into(), content: Content::Absent }]), Err(ErrorKind::InvalidInput), "{unnamed}");
    }
    assert_eq!((names(folder.path())?, names(&at("b"))?), (vec!["a".to_owned(), "b".to_owned()], vec!["old".to_owned(), "older".to_owned()]));
    place([put("a", Content::Copy(at("b"))), put("b", Content::Copy(at("a")))])?;
    assert_eq!((names(&at("a"))?, fs_err::read(at("b"))?), (vec!["old".to_owned(), "older".to_owned()], b"a".to_vec()), "two paths trade places");
    place([put("a", Content::Absent), put("a/new", file(b"new")), put("a/kept", Content::Copy(at("a")))])?;
    assert_eq!((names(&at("a"))?, names(&at("a/kept"))?), (vec!["kept".to_owned(), "new".to_owned()], vec!["old".to_owned(), "older".to_owned()]));
    Ok(())
}

#[test]
fn a_published_folder_keeps_or_exchanges_what_has_its_name() -> io::Result<()> {
    let folder = TempDir::new()?;
    let path = folder.path().join("release");
    let published = |name: &str, taken| {
        let staged = TempDir::new_in(folder.path())?;
        fs_err::write(staged.path().join(name), name)?;
        publish(staged, &path, taken)?;
        names(&path)
    };
    assert_eq!(published("first", Taken::Keep)?, ["first"]);
    assert_eq!(published("second", Taken::Keep)?, ["first"]);
    assert_eq!(published("third", Taken::Exchange)?, ["third"]);
    assert_eq!(names(folder.path())?, ["release"], "no staged folder stays");
    Ok(())
}
