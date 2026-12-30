use core::assert_matches;
use std::io::{self, ErrorKind};
use std::os::unix::fs::MetadataExt;

use rstest::rstest;
use tempfile::NamedTempFile;
use zirbana_filesystem::Owner;

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::empty("")]
#[case::group_alone(":tls")]
#[case::group_left_out("mosquitto:")]
#[case::three_parts("mosquitto:tls:tls")]
#[case::path("etc/mosquitto")]
#[case::space("mosquitto tls")]
#[case::id_that_keeps_the_owner_per_chown("4294967295")]
#[case::id_past_32_bits("4294967296")]
#[case::group_id_past_32_bits("0:4294967296")]
fn text_that_names_no_account_is_refused(#[case] text: &str) {
    assert_matches!(text.parse::<Owner>(), Err(refused) if refused.kind() == ErrorKind::InvalidInput, "`{text}`");
}

#[rstest]
#[case::user("a-user-nobody-has")]
#[case::group("0:a-group-nobody-has")]
fn a_file_keeps_its_owner_when_the_new_one_is_unknown(#[case] unknown: &str) -> io::Result<()> {
    let file = NamedTempFile::new()?;
    let owner = || file.as_file().metadata().map(|metadata| (metadata.uid(), metadata.gid()));
    let (user, group) = owner()?;
    format!("{user}:{group}").parse::<Owner>()?.give(file.path())?;
    assert_matches!(unknown.parse::<Owner>()?.give(file.path()), Err(refused) if refused.kind() == ErrorKind::InvalidInput, "`{unknown}`");
    assert_eq!(owner()?, (user, group));
    Ok(())
}
