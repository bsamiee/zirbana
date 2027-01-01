use core::{error::Error, num::NonZero};
use std::io::ErrorKind;
use std::{collections::BTreeSet, path::Path, process::Command};

use jiff::Timestamp;
use proptest::collection::vec;
use proptest::prelude::{ProptestConfig, Strategy, TestCaseError, prop_assert_eq};
use proptest::{property_test, sample::select};
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use rstest::rstest;
use russh::keys::ssh_key::certificate::{Builder, CertType};
use russh::keys::{Certificate, PublicKeyBase64};
use tempfile::{NamedTempFile, TempDir};
use zirbana_faults::block_on;
use zirbana_ssh::{Client, ClientConfig, SshError, host_keys::HostKeys};

use super::{key, server};

// --- [VALUES] --------------------------------------------------------------------------

const HOST_KEY: u8 = 1;
const AUTHORITY: u8 = 2;

// --- [TYPES] ---------------------------------------------------------------------------

struct HostCertificate {
    issuer: u8 = AUTHORITY,
    principal: &'static str = "127.0.0.1",
    critical_option: Option<&'static str> = None,
    kind: CertType = CertType::Host,
}

impl HostCertificate {
    fn sign(&self) -> Result<Certificate, Box<dyn Error>> {
        let valid_after = u64::try_from(Timestamp::now().as_second())? - 60;
        let mut builder = Builder::new_with_random_nonce(&mut UnwrapErr(SysRng), key(HOST_KEY).public_key().key_data().clone(), valid_after, valid_after + 3_600)?;
        builder.cert_type(self.kind)?.valid_principal(self.principal)?;
        self.critical_option.map(|name| builder.critical_option(name, "").map(drop)).transpose()?;
        Ok(builder.sign(&key(self.issuer))?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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
#[case::a_known_key(false, "* <presented>", Ok(()))]
#[case::a_known_key_beside_an_unreadable_line(false, "* ssh-ed25519 AAAA\n* <presented>", Ok(()))]
#[case::a_known_key_beside_an_unreadable_revocation(false, "* <presented>\n@revoked * ssh-ed25519 AAAA", Err(Some(2)))]
#[case::a_known_key_beside_a_misspelled_marker(false, "* <presented>\n@Revoked * <other>", Err(Some(2)))]
#[case::a_known_key_beside_a_revocation_with_a_space_between_hosts(false, "* <presented>\n@revoked other.example, 127.0.0.1 <other>", Err(Some(2)))]
#[case::a_known_key_beside_a_revocation_with_an_invalid_hash(false, "* <presented>\n@revoked |1|AAAA|AAAA <other>", Err(Some(2)))]
#[case::a_host_nobody_knows(false, "", Err(None))]
#[case::another_key(false, "* <other>", Err(None))]
#[case::a_new_host(true, "", Ok(()))]
#[case::a_new_host_with_a_revoked_key(true, "@revoked * <presented>", Err(None))]
#[case::a_new_host_beside_a_known_key(true, "* <other>", Err(None))]
#[case::a_new_host_beside_a_known_authority(true, "@cert-authority * <other>", Err(None))]
#[case::a_new_host_beside_an_unreadable_key(true, "* ssh-ed25519 AAAA", Err(Some(1)))]
#[case::a_new_host_beside_an_unreadable_authority(true, "@cert-authority * ssh-ed25519 AAAA", Err(Some(1)))]
#[case::a_new_host_beside_an_unreadable_revocation_of_another_one(true, "@revoked other.example ssh-ed25519 AAAA", Ok(()))]
#[case::a_certificate_of_a_known_authority(false, "@cert-authority * <other>", Ok(()), Some(HostCertificate { .. }))]
#[case::a_certificate_of_another_issuer(false, "@cert-authority * <other>", Err(None), Some(HostCertificate { issuer: HOST_KEY, .. }))]
#[case::a_certificate_for_another_host(false, "@cert-authority * <other>", Err(None), Some(HostCertificate { principal: "127.0.0.2", .. }))]
#[case::a_certificate_with_an_option_nobody_knows(false, "@cert-authority * <other>", Err(None), Some(HostCertificate { critical_option: Some("force-command"), .. }))]
#[case::a_certificate_of_a_user(false, "@cert-authority * <other>", Err(None), Some(HostCertificate { kind: CertType::User, .. }))]
#[case::a_certificate_for_a_revoked_key(false, "@cert-authority * <other>\n@revoked * <presented>", Err(None), Some(HostCertificate { .. }))]
#[case::a_certificate_of_a_revoked_authority(false, "@cert-authority * <other>\n@revoked * <other>", Err(None), Some(HostCertificate { .. }))]
#[tokio::test]
async fn known_hosts_decide_whether_a_connection_trusts(
    #[case] accept_new: bool,
    #[case] lines: &str,
    #[case] trusted: Result<(), Option<usize>>,
    #[case(default(None))] certificate: Option<HostCertificate>,
) -> Result<(), Box<dyn Error>> {
    let (file, server) = (NamedTempFile::new()?, server(HOST_KEY).await?);
    let [presented, other] = [HOST_KEY, AUTHORITY].map(|seed| key(seed).public_key().to_string());
    fs_err::write(file.path(), lines.replace("<presented>", &presented).replace("<other>", &other))?;
    server.present(key(HOST_KEY), certificate.as_ref().map(HostCertificate::sign).transpose()?);
    let opening = async {
        let known = HostKeys::read([file.path().to_owned()], server.config.host.clone(), const { NonZero::new(22).unwrap() }).await?;
        Client::open(ClientConfig { trust: HostKeys { accept_new, ..known }, ..server.config.clone() }).await
    };
    let opened = match opening.await {
        Ok(client) => {
            assert_eq!(client.host_key().key_data(), key(HOST_KEY).public_key().key_data());
            Ok(())
        }
        Err(SshError::KnownHostsLine { line, .. }) => Err(Some(line)),
        Err(SshError::HostKey { source, .. }) => Err(source.and_then(|unreadable| {
            let SshError::KnownHostsLine { line, .. } = unreadable.downcast_ref::<SshError>()? else { return None };
            Some(*line)
        })),
        Err(refused) if refused.kind() == ErrorKind::PermissionDenied => Err(None),
        Err(failure) => return Err(failure.into()),
    };
    assert_eq!(opened, trusted, "{lines}");
    Ok(())
}
