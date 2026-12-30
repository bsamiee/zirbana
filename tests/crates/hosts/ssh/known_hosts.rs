use core::{error::Error, num::NonZero};
use std::{collections::BTreeSet, path::Path, process::Command};

use proptest::collection::vec;
use proptest::prelude::{ProptestConfig, Strategy, TestCaseError, prop_assert_eq};
use proptest::{property_test, sample::select};
use rstest::rstest;
use russh::keys::PublicKeyBase64;
use tempfile::{NamedTempFile, TempDir};
use zirbana_faults::block_on;
use zirbana_ssh::{SshError, host_keys::HostKeys};

use super::key;

// --- [FIXTURES] ------------------------------------------------------------------------

fn entries() -> impl Strategy<Value = Vec<String>> {
    let pattern = select(vec!["box.example", "Box.Example", "*.example", "b?x.example", "!box.example", "[box.example]:2222", "[*]:2222", "other.example", "*"]);
    let marker = select(vec!["", "", "", "@cert-authority ", "@revoked "]);
    let spacing = [select(vec!["", " ", "\t"]), select(vec![" ", "  ", "\t"]), select(vec![" ", "\t "])];
    let entry = (marker, vec(pattern, 1..4), spacing, 0..4_u8).prop_map(|(marker, hosts, [indent, before_type, before_key], seed)| {
        let identity = key(seed);
        format!("{indent}{marker}{}{before_type}{}{before_key}{} of # a comment\n", hosts.join(","), identity.algorithm(), identity.public_key_base64())
    });
    vec(entry, 0..5)
}

fn openssh_keys(file: &Path, host: &str, port: u16) -> Result<BTreeSet<(String, String)>, TestCaseError> {
    let lookup = |name: &str| -> Result<_, TestCaseError> {
        let output = Command::new("ssh-keygen").args(["-F", name, "-f"]).arg(file).output()?;
        let matches = String::from_utf8(output.stdout)?;
        let entries = matches.lines().filter(|line| !line.starts_with('#')).filter_map(|line| {
            let mut fields = line.split_whitespace().peekable();
            let marker = fields.next_if(|field| field.starts_with('@')).unwrap_or_default();
            Some((marker.to_owned(), fields.nth(2)?.to_owned()))
        });
        Ok(entries.collect::<BTreeSet<_>>())
    };
    match port {
        22 => lookup(host),
        _ => {
            let exact = lookup(&format!("[{host}]:{port}"))?;
            Ok(exact.into_iter().chain(lookup(host)?.into_iter().filter(|(marker, _)| !marker.is_empty())).collect())
        }
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = ProptestConfig::with_cases(96))]
fn host_keys_authorities_and_revocations_match_openssh(
    #[strategy = entries()] lines: Vec<String>,
    #[strategy = select(vec!["box.example", "BOX.example", "box2.example"])] host: &'static str,
    #[strategy = select(vec![22_u16, 2222])] port: u16,
    hashed: bool,
) {
    let folder = TempDir::new()?;
    let file = folder.path().join("known_hosts");
    fs_err::write(&file, format!("# trusted\n\n{}", lines.concat()))?;
    if hashed {
        Command::new("ssh-keygen").args(["-H", "-f"]).arg(&file).output()?.status.exit_ok()?;
    }
    let port = NonZero::try_from(port)?;
    let loaded = block_on(async { Ok(HostKeys::read([folder.path().join("absent"), file.clone()], host.into(), port).await?) })?;
    let groups = [("", loaded.keys), ("@cert-authority", loaded.authorities), ("@revoked", loaded.revoked)];
    let keys = groups.into_iter().flat_map(|(marker, keys)| keys.into_iter().map(move |key| (marker.to_owned(), key.public_key_base64()))).collect::<BTreeSet<_>>();
    prop_assert_eq!(keys, openssh_keys(&file, &host.to_ascii_lowercase(), port.get())?);
}

#[rstest]
#[case::invalid_revoked_key("[box.example]:2222 <key>\n@revoked box.example ssh-ed25519 AAAA", [Some(2), Some(2)])]
#[case::misspelled_marker("[box.example]:2222 <key>\n@Revoked box.example <key>", [Some(2), Some(2)])]
#[case::space_between_hosts("[box.example]:2222 <key>\n@revoked other.example, box.example <key>", [Some(2), Some(2)])]
#[case::invalid_host_hash("[box.example]:2222 <key>\n@revoked |1|AAAA|AAAA <key>", [Some(2), Some(2)])]
#[case::unrelated_revocation("[box.example]:2222 <key>\n@revoked other.example ssh-ed25519 AAAA", [None, None])]
#[case::only_matching_key("other.example <key>\n[box.example]:2222 ssh-ed25519 AAAA", [Some(2), None])]
#[case::only_matching_authority("@cert-authority *.example ssh-ed25519 AAAA", [Some(1), None])]
#[case::another_matching_key("[box.example]:2222 <key>\n[box.example]:2222 ssh-ed25519 AAAA", [None, None])]
#[tokio::test]
async fn malformed_entries_fail_only_when_they_affect_trust(#[case] contents: &str, #[case] expected: [Option<usize>; 2]) -> Result<(), Box<dyn Error>> {
    let file = NamedTempFile::new()?;
    fs_err::write(file.path(), contents.replace("<key>", &key(1).public_key().to_openssh()?))?;
    let (path, port) = ([file.path().to_owned()], const { NonZero::new(2222).unwrap() });
    let keys = HostKeys::read(path.clone(), "box.example".into(), port).await.map(drop);
    let revoked = HostKeys::read_revoked(path, "box.example".into(), port).await.map(drop);
    let lines = [keys, revoked].map(|read| match read {
        Ok(()) => Ok(None),
        Err(SshError::KnownHostsLine { line, .. }) => Ok(Some(line)),
        Err(error) => Err(error),
    });
    assert_eq!(lines.into_iter().collect::<Result<Vec<_>, _>>()?, expected, "lines that stop the reader of keys and the reader of revoked keys: {contents}");
    Ok(())
}
