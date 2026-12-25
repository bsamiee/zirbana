use core::assert_matches;
use core::error::Error;
use core::future::ready;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::BTreeSet;
use std::io;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use jiff::Timestamp;
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::property_test;
use proptest::sample::select;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use rstest::rstest;
use russh::keys::ssh_key::certificate::{Builder, CertType};
use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::keys::{Certificate, HashAlg, PrivateKey};
use russh::server::{self, Config, Handler, VerifiedPublicKey};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::runtime::Runtime;
use zirbana_ssh::authentication::Auth;
use zirbana_ssh::host_keys::HostKeyPolicy;
use zirbana_ssh::{Client, ClientConfig, SshError};

// --- [FIXTURES] ------------------------------------------------------------------------

const HOST: &str = "127.0.0.1";

const PRESENTED: u8 = 1;

const AUTHORITY: u8 = 2;

fn key(seed: u8) -> PrivateKey { Ed25519Keypair::from_seed(&[seed; 32]).into() }

struct Anyone;

impl Handler for Anyone {
    type Error = russh::Error;

    fn auth_publickey(&mut self, _: &str, _: VerifiedPublicKey<'_>) -> impl Future<Output = Result<server::Auth, russh::Error>> + Send { ready(Ok(server::Auth::Accept)) }
}

#[derive(Debug, Clone)]
struct Line {
    marker: &'static str,
    names: Vec<&'static str>,
    gaps: [&'static str; 3],
    seed: u8,
}

impl Line {
    fn written(&self) -> Result<String, Box<dyn Error>> {
        let Self { marker, names, gaps: [first, second, third], seed } = self;
        let stated = key(*seed).public_key().to_openssh()?;
        let (kind, encoded) = stated.split_once(' ').ok_or("a key names its kind")?;
        Ok(format!("{first}{marker}{}{second}{kind}{third}{encoded} of # a comment\n", names.join(",")))
    }
}

fn lines() -> impl Strategy<Value = Vec<Line>> {
    let names = select(vec!["box.example", "Box.Example", "*.example", "b?x.example", "!box.example", "[box.example]:2222", "[*]:2222", "other.example", "*"]);
    let line = (select(vec!["", "", "", "@cert-authority ", "@revoked "]), vec(names, 1..4), [select(vec!["", " ", "\t"]), select(vec![" ", "  ", "\t"]), select(vec![" ", "\t "])], 0..4_u8);
    vec(line.prop_map(|(marker, stated, gaps, seed)| Line { marker, names: stated, gaps, seed }), 0..5)
}

fn body(key: &str) -> Option<&str> { key.split_whitespace().find(|field| field.starts_with("AAAA")) }

fn stated(HostKeyPolicy { keys, authorities, revoked, .. }: &HostKeyPolicy) -> Result<BTreeSet<(&'static str, String)>, Box<dyn Error>> {
    let marked = [("", keys), ("@cert-authority", authorities), ("@revoked", revoked)];
    marked.into_iter().flat_map(|(marker, listed)| listed.iter().map(move |key| Ok((marker, body(&key.to_openssh()?).ok_or("a key without its body")?.to_owned())))).collect()
}

fn listed(file: &Path, name: &str) -> Result<BTreeSet<(&'static str, String)>, Box<dyn Error>> {
    let listed = String::from_utf8(Command::new("ssh-keygen").args(["-F", name, "-f"]).arg(file).output()?.stdout)?;
    let entries = listed.lines().filter(|line| !line.starts_with('#')).filter_map(|line| {
        let marker = ["@cert-authority", "@revoked"].into_iter().find(|marker| line.trim_start().starts_with(marker));
        Some((marker.unwrap_or_default(), body(line)?.to_owned()))
    });
    Ok(entries.collect())
}

fn found(file: &Path, host: &str, port: u16) -> Result<BTreeSet<(&'static str, String)>, Box<dyn Error>> {
    if port == 22 {
        return listed(file, host);
    }
    let (exact, plain) = (listed(file, &format!("[{host}]:{port}"))?, listed(file, host)?);
    let has_authority = exact.iter().any(|(marker, _)| *marker == "@cert-authority");
    let general = plain.into_iter().filter(|(marker, _)| *marker == "@revoked" || *marker == "@cert-authority" && !has_authority);
    Ok(exact.iter().cloned().chain(general).collect())
}

async fn presenting(identities: Vec<(PrivateKey, Option<Certificate>)>) -> Result<NonZero<u16>, Box<dyn Error>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let port = NonZero::try_from(listener.local_addr()?.port())?;
    tokio::spawn(async move {
        for (host, certificate) in identities {
            let mut config = Config::default();
            (config.keys, config.certificates) = (vec![host], certificate.into_iter().collect());
            let (socket, _) = listener.accept().await?;
            tokio::spawn(async move { server::run_stream(Arc::new(config), socket, Anyone).await?.await });
        }
        Ok::<_, io::Error>(())
    });
    Ok(port)
}

fn options(port: NonZero<u16>, host_keys: HostKeyPolicy) -> ClientConfig { ClientConfig::new(HOST.into(), port, "fixture".into(), Auth::Key(Arc::new(key(0))), host_keys) }

struct Issue {
    by: u8,
    host: &'static str = HOST,
    lasts: u64 = 3_600,
    option: Option<&'static str> = None,
}

impl Issue {
    fn certificate(&self) -> Result<Certificate, Box<dyn Error>> {
        let since = u64::try_from(Timestamp::now().as_second())? - 60;
        let mut builder = Builder::new_with_random_nonce(&mut UnwrapErr(SysRng), key(PRESENTED).public_key().key_data().clone(), since, since + self.lasts)?;
        builder.cert_type(CertType::Host)?.valid_principal(self.host)?;
        self.option.map(|name| builder.critical_option(name, "").map(drop)).transpose()?;
        Ok(builder.sign(&key(self.by))?)
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = ProptestConfig::with_cases(96))]
fn a_host_is_trusted_with_the_keys_openssh_finds_for_it(
    #[strategy = lines()] lines: Vec<Line>,
    #[strategy = select(vec!["box.example", "BOX.example", "box2.example"])] host: &'static str,
    #[strategy = select(vec![22_u16, 2222])] port: u16,
    hashed: bool,
) {
    let read = || -> Result<_, Box<dyn Error>> {
        let folder = TempDir::new()?;
        let file = folder.path().join("known_hosts");
        fs_err::write(&file, format!("# trusted\n\n{}", lines.iter().map(Line::written).collect::<Result<String, _>>()?))?;
        if hashed {
            Command::new("ssh-keygen").args(["-H", "-f"]).arg(&file).output()?.status.exit_ok()?;
        }
        let unknown = HostKeyPolicy { accepts_new: true, ..HostKeyPolicy::default() };
        let policy = Runtime::new()?.block_on(unknown.with_known_hosts([folder.path().join("absent"), file.clone()], host.into(), NonZero::try_from(port)?))?;
        Ok((stated(&policy)?, found(&file, &host.to_ascii_lowercase(), port)?))
    };
    let (stated, found) = read().map_err(|failure| TestCaseError::fail(failure.to_string()))?;
    prop_assert_eq!(stated, found);
}

#[rstest]
#[case::revocation("[box.example]:2222 <key>\n@revoked box.example ssh-ed25519 AAAA", Some(2))]
#[case::revocation_with_a_misspelled_marker("[box.example]:2222 <key>\n@Revoked box.example <key>", Some(2))]
#[case::revocation_with_a_space_between_hosts("[box.example]:2222 <key>\n@revoked other.example, box.example <key>", Some(2))]
#[case::revocation_of_nobody_knows_whom("[box.example]:2222 <key>\n@revoked |1|AAAA|AAAA <key>", Some(2))]
#[case::revocation_for_another("[box.example]:2222 <key>\n@revoked other.example ssh-ed25519 AAAA", None)]
#[case::only_key_of_the_host("other.example <key>\n[box.example]:2222 ssh-ed25519 AAAA", Some(2))]
#[case::only_authority_of_the_host("@cert-authority *.example ssh-ed25519 AAAA", Some(1))]
#[case::only_authority_of_the_port("@cert-authority box.example <key>\n@cert-authority [box.example]:2222 ssh-ed25519 AAAA", Some(2))]
#[case::beside_a_key_of_the_host("[box.example]:2222 <key>\n[box.example]:2222 ssh-ed25519 AAAA", None)]
#[tokio::test]
async fn a_line_that_cannot_be_read_refuses_where_it_can_change_the_answer(#[case] written: &str, #[case] want: Option<usize>) -> Result<(), Box<dyn Error>> {
    let file = tempfile::NamedTempFile::new()?;
    fs_err::write(file.path(), written.replace("<key>", &key(PRESENTED).public_key().to_openssh()?))?;
    let unknown = HostKeyPolicy { accepts_new: true, ..HostKeyPolicy::default() };
    let read = unknown.with_known_hosts([file.path().to_owned()], "box.example".into(), const { NonZero::new(2222).unwrap() }).await;
    assert_eq!(read.err().and_then(|refused| if let SshError::KnownHostsLine { line, .. } = refused { Some(line) } else { None }), want, "{written}");
    Ok(())
}

#[rstest]
#[case::issued_by_the_authority(Issue { by: AUTHORITY, .. }, &[], true)]
#[case::issued_by_another(Issue { by: PRESENTED, .. }, &[], false)]
#[case::expired(Issue { by: AUTHORITY, lasts: 30, .. }, &[], false)]
#[case::issued_to_another_host(Issue { by: AUTHORITY, host: "127.0.0.2", .. }, &[], false)]
#[case::bound_to_an_unknown_option(Issue { by: AUTHORITY, option: Some("force-command"), .. }, &[], false)]
#[case::of_a_revoked_key(Issue { by: AUTHORITY, .. }, &[PRESENTED], false)]
#[case::of_a_revoked_authority(Issue { by: AUTHORITY, .. }, &[AUTHORITY], false)]
#[case::beside_another_revoked_key(Issue { by: AUTHORITY, .. }, &[0], true)]
#[tokio::test]
async fn a_certificate_is_an_identity_only_as_its_authority_issued_it(
    #[case] issue: Issue,
    #[case] revoked: &[u8],
    #[case] accepted: bool,
    #[values(false, true)] accepts_new: bool,
) -> Result<(), Box<dyn Error>> {
    let port = presenting(vec![(key(PRESENTED), Some(issue.certificate()?))]).await?;
    let public = |seed: u8| key(seed).public_key().clone();
    let policy = HostKeyPolicy { authorities: vec![public(0), public(AUTHORITY)], revoked: revoked.iter().copied().map(public).collect(), accepts_new, ..HostKeyPolicy::default() };
    match Client::open(options(port, policy)).await {
        Ok(client) => assert_eq!((accepted, client.host_key().key_data()), (true, public(PRESENTED).key_data())),
        Err(refused) => {
            assert_matches!(refused, SshError::HostIdentity { .. });
            assert!(!accepted, "{refused:?}");
        }
    }
    Ok(())
}

#[rstest]
#[case::unknown(HostKeyPolicy::default())]
#[case::unknown_beside_a_revoked_key(HostKeyPolicy { revoked: vec![key(0).public_key().clone()], ..HostKeyPolicy::default() })]
#[tokio::test]
async fn a_host_seen_once_is_known_by_that_key_from_then_on(#[case] policy: HostKeyPolicy) -> Result<(), Box<dyn Error>> {
    let port = presenting([PRESENTED, PRESENTED, AUTHORITY].map(|seed| (key(seed), None)).into()).await?;
    let first = Client::open(options(port, HostKeyPolicy { accepts_new: true, ..policy })).await?;
    let again = first.reconnect().await?;
    assert_matches!(again.reconnect().await, Err(SshError::HostKey { expected, .. }) if expected == [key(PRESENTED).fingerprint(HashAlg::Sha256)]);
    Ok(())
}
