use std::io;
use std::path::Path;
use std::process::Command;

use itertools::Itertools;
use zirbana_filesystem::locks::{Access, LockFile};
use zirbana_filesystem::{digest, existing};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn nuget_config(scratch: &Path) -> io::Result<String> {
    let project = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../sdks/dotnet/Zirbana.Definition");
    let entries = fs_err::read_dir(&project)?.map(|entry| entry.and_then(|entry| Ok(entry.file_type()?.is_file().then(|| entry.path()))));
    let sources = entries.filter_map(Result::transpose).collect::<io::Result<Vec<_>>>()?.into_iter().chain([project.with_file_name("Directory.Build.props")]).sorted();
    let content = sources.map(|path| fs_err::read(&path).map(|text| [path.as_os_str().as_encoded_bytes(), text.as_slice()].concat())).collect::<io::Result<Vec<_>>>()?.concat();
    let folder = scratch.join("definition").join(hex::encode(digest(content.as_slice())?));
    let source = folder.join("source");
    let _packing = LockFile::new(folder.join("lock")).lock(Access::Exclusive)?;
    existing(fs_err::metadata(&source))?.map_or_else(|| pack(&project, &source), |_| Ok(()))?;
    Ok(format!(
        r#"<configuration>
  <packageSources><clear /><add key="definition" value="{}" /></packageSources>
  <config><add key="globalPackagesFolder" value="{}" /></config>
</configuration>
"#,
        source.display(),
        folder.join("packages").display()
    ))
}

fn pack(project: &Path, source: &Path) -> io::Result<()> {
    let pending = source.with_extension("pending");
    let output = Command::new("dotnet").args(["pack", "--nologo", "--output"]).arg(&pending).arg(project).output()?;
    let printed = || io::Error::other(String::from_utf8_lossy(&[output.stdout.as_slice(), &output.stderr].concat()).into_owned());
    output.status.success().then_some(()).ok_or_else(printed)?;
    fs_err::rename(pending, source)
}
