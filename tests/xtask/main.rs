use core::error::Error;

use itertools::Itertools;
use xtask::Changes;

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn each_package_holds_what_its_sources_generate_and_nothing_older() -> Result<(), Box<dyn Error>> {
    let Changes { written, removed } = Changes::new()?;
    let outdated = written.keys().chain(&removed).map(|path| path.display()).join("\n");
    assert_eq!(outdated, "", "`cargo xtask generate` writes or removes these files");
    Ok(())
}
