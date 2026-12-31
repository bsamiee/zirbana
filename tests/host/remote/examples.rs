use core::num::NonZero;
use core::time::Duration;
use std::ffi::OsStr;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;

use fs_err::os::unix::fs::FileExt;
use tempfile::TempDir;
use uuid::Uuid;
use zirbana_accounts_tests::Outcome;
use zirbana_code_hosts_tests::committed;

use crate::support::deployment::{APPLY, Deployment, asset};
use crate::support::fixtures::eventually;
use crate::support::{ENGINE, examples};

// --- [FIXTURES] ------------------------------------------------------------------------

fn engine_for_images() -> Outcome<TempDir> {
    const STORE: &[u8] = b"/nix/store/";
    const LOADERS: &str = cfg_select! {
        target_arch = "aarch64" => "/lib",
        _ => "/lib64",
    };
    let (engines, platform) = (TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?, asset()?.trim_start_matches("zirbana-"));
    let engine = engines.path().join(platform).join("native/zirbana");
    fs_err::create_dir_all(engine.with_file_name(""))?;
    fs_err::copy(ENGINE, &engine)?;
    let file = fs_err::OpenOptions::new().read(true).write(true).open(engine)?;
    let mut head = vec![0; 1 << 16];
    file.read_exact_at(&mut head, 0)?;
    let Some(offset) = head.windows(STORE.len()).position(|bytes| bytes == STORE) else { return Ok(engines) };
    let loader = head.split_at(offset).1.split(|byte| *byte == 0).next().unwrap_or_default();
    let name = Path::new(OsStr::from_bytes(loader)).file_name().ok_or("the engine names no loader")?;
    let mut installed = Path::new(LOADERS).join(name).into_os_string().into_vec();
    installed.resize(loader.len(), 0);
    file.write_all_at(&installed, offset.try_into()?)?;
    Ok(engines)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_csharp_team_deploys_its_typed_queue_and_an_order_over_http_has_the_receipt_of_its_job() -> Outcome {
    const PORT: NonZero<u16> = NonZero::new(8080).unwrap();
    const WITH_A_BUILD: Duration = Duration::from_mins(7);
    let shop = Deployment::on("orders", ["server"]).await?;
    let ([server], root) = (&shop.machines, shop.root.path());
    examples::copy("orders", root)?;
    examples::pack(root, Some(engine_for_images()?.path())).await?;
    let declared = fs_err::read_to_string(root.join("backend.cs"))?;
    let definition = declared.replace("203.0.113.7", &server.address().to_string()).replace(r#"Backend("orders""#, &format!(r#"Backend("{}""#, shop.backend));
    committed(root, &[("backend.cs", &definition)], &[])?;
    shop.applied(&mut shop.engine(APPLY), WITH_A_BUILD).await?.whole()?;

    let (visitor, orders) = (reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(5)).build()?, format!("http://127.0.0.1:{}/orders/a-1", server.reach(PORT).await?));
    let job = visitor.post(format!("{orders}?cents=1999")).send().await?.error_for_status()?.json::<Uuid>().await?;
    let received = eventually(async || {
        let receipt = visitor.get(format!("{orders}/receipt")).send().await?.error_for_status()?.json::<Option<Uuid>>().await?;
        Ok(receipt.ok_or("the worker has not handled the job of the order")?)
    });
    assert_eq!(received.await?, job);
    assert_eq!(server.query("shop_db", "select id, cents, receipt from orders").await?, format!("a-1|1999|{job}"));
    Ok(())
}
