use core::error::Error;

use bollard::models::ExecConfig;
use serde_json::{Value, json};

use crate::support::checkout::Checkout;
use crate::support::endpoint::local_docker;
use crate::support::{BUSYBOX, succeeded};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_container_has_the_files_of_its_declaration_and_follows_a_renewed_secret() -> Result<(), Box<dyn Error>> {
    const KEY: &str = "SEARCH_KEY";
    const LISTING: &str = "cd /etc/search && for file in *; do stat -c '%n %U %a' $file; cat $file; echo; done";
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "files")?;
    let define = |files: Value| trial.define(&json!({ "local": { "containers": [{ "id": "container:search", "image": BUSYBOX, "command": ["httpd", "-f"], "files": files }] } }));
    let listed = async |key: &str| {
        succeeded(trial.engine(&["apply"])?.env(KEY, key).output().await?)?;
        let listing = ExecConfig { cmd: Some(["sh", "-c", LISTING].map(str::to_owned).into()), ..ExecConfig::default() };
        Ok::<_, Box<dyn Error>>(String::from_utf8(docker.output(&trial.project.container_name("search"), listing).await?)?)
    };

    let private = json!({ "content": { "join": { "parts": ["key=", { "secret": { "name": KEY } }] } }, "owner": "nobody" });
    define(json!({ "/etc/search/site.conf": "port 80", "/etc/search/tls.pem": private }))?;
    assert_eq!(listed("first").await?, "site.conf root 644\nport 80\ntls.pem nobody 600\nkey=first\n");
    assert_eq!(listed("second").await?, "site.conf root 644\nport 80\ntls.pem nobody 600\nkey=second\n");
    define(json!({ "/etc/search/site.conf": { "content": "port 81", "mode": "0600" } }))?;
    assert_eq!(listed("second").await?, "site.conf root 600\nport 81\n", "a file leaves with its declaration");
    Ok(())
}

#[tokio::test]
async fn a_process_serves_its_own_file_in_place_of_the_one_of_its_app() -> Result<(), Box<dyn Error>> {
    const PAGE: &str = "/srv/page/index.html";
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "page")?;
    let web = json!({ "entry": ["httpd", "-f", "-p", "8080", "-h", "/srv/page"], "port": 8080, "files": { (PAGE): "from the process" } });
    let app = json!({ "id": "app:page", "source": { "image": { "reference": BUSYBOX } }, "files": { (PAGE): "from the app" }, "processes": { "web": web } });
    trial.define(&json!({ "apps": [app] }))?;
    let up = trial.up().await?;
    let page = reqwest::get(format!("http://{}/", up.address)).await?.error_for_status()?.text().await?;
    up.interrupted().await?;
    assert_eq!(page, "from the process");
    Ok(())
}
