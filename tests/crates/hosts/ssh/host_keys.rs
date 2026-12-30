use core::{assert_matches, error::Error, future::ready, num::NonZero, pin::pin};
use std::io::ErrorKind;
use std::sync::Arc;

use jiff::Timestamp;
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use rstest::rstest;
use russh::keys::ssh_key::certificate::{Builder, CertType};
use russh::keys::{Certificate, HashAlg, PrivateKey};
use russh::server::{self, Config, Handler, VerifiedPublicKey};
use tempfile::NamedTempFile;
use tokio::{net::TcpListener, task::JoinSet};
use zirbana_ssh::host_keys::{HostKeys, Trust};
use zirbana_ssh::{Client, ClientConfig, SshError};

use super::{client_config, key};

// --- [FIXTURES] ------------------------------------------------------------------------

const HOST: &str = "127.0.0.1";
const HOST_KEY: u8 = 1;
const AUTHORITY: u8 = 2;

struct HostCertificate {
    issuer: u8 = AUTHORITY,
    principal: &'static str = HOST,
    valid_seconds: u64 = 3_600,
    critical_option: Option<&'static str> = None,
    kind: CertType = CertType::Host,
}

impl HostCertificate {
    fn sign(&self) -> Result<Certificate, Box<dyn Error>> {
        let valid_after = u64::try_from(Timestamp::now().as_second())? - 60;
        let mut builder = Builder::new_with_random_nonce(&mut UnwrapErr(SysRng), key(HOST_KEY).public_key().key_data().clone(), valid_after, valid_after + self.valid_seconds)?;
        builder.cert_type(self.kind)?.valid_principal(self.principal)?;
        self.critical_option.map(|name| builder.critical_option(name, "").map(drop)).transpose()?;
        Ok(builder.sign(&key(self.issuer))?)
    }
}

struct PublicKeyServer;

impl Handler for PublicKeyServer {
    type Error = russh::Error;

    fn auth_publickey(&mut self, _: &str, _: VerifiedPublicKey<'_>) -> impl Future<Output = Result<server::Auth, Self::Error>> + Send { ready(Ok(server::Auth::Accept)) }
}

async fn with_identities<const COUNT: usize>(
    identities: [(PrivateKey, Option<Certificate>); COUNT],
    trust: Trust,
    test: impl AsyncFnOnce(ClientConfig) -> Result<(), Box<dyn Error>>,
) -> Result<(), Box<dyn Error>> {
    let listener = TcpListener::bind((HOST, 0)).await?;
    let port = NonZero::try_from(listener.local_addr()?.port())?;
    let mut sessions = JoinSet::new();
    let accept = async {
        for (host_key, certificate) in identities {
            let mut config = Config::default();
            config.keys = vec![host_key];
            config.certificates = certificate.into_iter().collect();
            let (socket, _) = listener.accept().await?;
            let (_, session) = server::start_stream(Arc::new(config), socket, PublicKeyServer).await?;
            sessions.spawn(session);
        }
        Ok::<_, Box<dyn Error>>(())
    };
    let mut connection = pin!(test(ClientConfig { trust, ..client_config(HOST, port) }));
    tokio::select! {
        result = &mut connection => result,
        accepted = Box::pin(accept) => {
            accepted?;
            connection.await
        }
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::trusted_authority(HostCertificate { .. }, &[0], true)]
#[case::untrusted_issuer(HostCertificate { issuer: HOST_KEY, .. }, &[], false)]
#[case::expired(HostCertificate { valid_seconds: 30, .. }, &[], false)]
#[case::different_principal(HostCertificate { principal: "127.0.0.2", .. }, &[], false)]
#[case::unsupported_critical_option(HostCertificate { critical_option: Some("force-command"), .. }, &[], false)]
#[case::certificate_of_a_user(HostCertificate { kind: CertType::User, .. }, &[], false)]
#[case::revoked_host_key(HostCertificate { .. }, &[HOST_KEY], false)]
#[case::revoked_authority(HostCertificate { .. }, &[AUTHORITY], false)]
#[tokio::test]
async fn host_certificates_require_a_trusted_issuer_and_valid_host_identity(#[case] certificate: HostCertificate, #[case] revoked: &[u8], #[case] accepted: bool) -> Result<(), Box<dyn Error>> {
    let public = |seed| key(seed).public_key().clone();
    let trust = Trust::Keys(HostKeys { authorities: vec![public(0), public(AUTHORITY)], revoked: revoked.iter().copied().map(public).collect(), .. });
    with_identities([(key(HOST_KEY), Some(certificate.sign()?))], trust, async |options| {
        match Client::open(options).await {
            Ok(client) => assert_eq!((accepted, client.host_key().key_data()), (true, public(HOST_KEY).key_data())),
            Err(refused) => assert_eq!((accepted, refused.kind()), (false, ErrorKind::PermissionDenied), "{refused:?}"),
        }
        Ok(())
    })
    .await
}

#[rstest]
#[case::known_key(Trust::Keys, "* <presented>", true)]
#[case::unknown_key(Trust::Keys, "", false)]
#[case::other_key_than_known(Trust::Keys, "* <other>", false)]
#[case::first_use(HostKeys::or_first_use, "", true)]
#[case::first_use_of_a_revoked_key(HostKeys::or_first_use, "@revoked * <presented>", false)]
#[case::first_use_beside_a_known_key(HostKeys::or_first_use, "* <other>", false)]
#[case::first_use_beside_a_known_authority(HostKeys::or_first_use, "@cert-authority * <other>", false)]
#[tokio::test]
async fn an_unknown_key_is_accepted_at_first_use_alone(#[case] trust: fn(HostKeys) -> Trust, #[case] lines: &str, #[case] accepted: bool) -> Result<(), Box<dyn Error>> {
    let file = NamedTempFile::new()?;
    fs_err::write(file.path(), lines.replace("<presented>", &key(HOST_KEY).public_key().to_string()).replace("<other>", &key(AUTHORITY).public_key().to_string()))?;
    let known = HostKeys::read([file.path().to_owned()], HOST.into(), const { NonZero::new(22).unwrap() }).await?;
    with_identities([(key(HOST_KEY), None)], trust(known), async |options| {
        match Client::open(options).await {
            Ok(_) => assert!(accepted, "the host key was accepted"),
            Err(refused) => {
                assert_matches!(refused, SshError::HostKey { .. });
                assert!(!accepted, "{refused:?}");
            }
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn reconnect_rejects_a_change_to_the_first_accepted_key() -> Result<(), Box<dyn Error>> {
    let identities = [HOST_KEY, HOST_KEY, AUTHORITY].map(|seed| (key(seed), None));
    with_identities(identities, HostKeys::default().or_first_use(), async |options| {
        let first = Client::open(options).await?;
        let second = first.reconnect().await?;
        assert_matches!(second.reconnect().await, Err(SshError::HostKey { presented, .. }) if *presented == key(AUTHORITY).fingerprint(HashAlg::Sha256));
        Ok(())
    })
    .await
}
