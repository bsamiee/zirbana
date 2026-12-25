use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::borrow::Cow;
use std::sync::Arc;

use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use rstest::rstest;
use russh::kex::{CURVE25519, EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT, EXTENSION_SUPPORT_AS_CLIENT};
use russh::keys::{Algorithm, PrivateKey};
use russh::{Preferred, kex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, duplex};
use tokio::time::timeout;
use zirbana_ssh::authentication::Auth;
use zirbana_ssh::host_keys::HostKeyPolicy;
use zirbana_ssh::{Client, ClientConfig};

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn offered(kex: Cow<'static, [kex::Name]>) -> Result<Vec<String>, Box<dyn Error>> {
    let (near, far) = duplex(1 << 16);
    let login = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?;
    let stated =
        ClientConfig::new("box.example".into(), const { NonZero::new(22).unwrap() }, "fixture".into(), Auth::Key(Arc::new(login)), HostKeyPolicy { accepts_new: true, ..HostKeyPolicy::default() });
    let options = ClientConfig { preferred: Preferred { kex, ..Preferred::DEFAULT }, ..stated };
    let offer = async {
        let mut far = BufReader::new(far);
        far.write_all(b"SSH-2.0-peer\r\n").await?;
        far.read_line(&mut String::new()).await?;
        far.read_exact(&mut [0; 22]).await?;
        let mut names = vec![0; far.read_u32().await?.try_into()?];
        far.read_exact(&mut names).await?;
        Ok(str::from_utf8(&names)?.split(',').map(str::to_owned).collect())
    };
    timeout(Duration::from_secs(10), async {
        tokio::select! {
            names = offer => names,
            opened = Box::pin(Client::open_stream(options, near)) => Err(format!("the client ended before its offer: {opened:?}").into()),
        }
    })
    .await?
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::without_the_extensions(&[CURVE25519], &["curve25519-sha256", "ext-info-c", "kex-strict-c-v00@openssh.com"])]
#[case::with_one_of_them(&[EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT, CURVE25519], &["kex-strict-c-v00@openssh.com", "curve25519-sha256", "ext-info-c"])]
#[case::with_both(&[CURVE25519, EXTENSION_SUPPORT_AS_CLIENT, EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT], &["curve25519-sha256", "ext-info-c", "kex-strict-c-v00@openssh.com"])]
#[tokio::test]
async fn a_stated_key_exchange_list_keeps_strict_key_exchange(#[case] stated: &'static [kex::Name], #[case] want: &[&str]) -> Result<(), Box<dyn Error>> {
    assert_eq!(offered(stated.into()).await?, want);
    Ok(())
}
