use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Lookup, Supplier};
use zirbana_accounts_tests::{Answers, Outcome, Shelf, google_key};
use zirbana_compute::logins::{KeyAuthority, KeyChange, LoginKey, Logins};
use zirbana_compute::machines::{self, BootDisk, Machine, Size};

use crate::google::project;

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_key_comes_and_goes_in_the_metadata_of_an_instance_and_leaves_all_others_there() -> Outcome {
    const KEYS: [&str; 3] = ["ssh-ed25519 AAAA", "ssh-ed25519 BBBB", "ssh-ed25519 CCCC web"];
    let shelf = Shelf::google(|objects| {
        let keys = "deploy:ssh-ed25519 AAAA google-ssh-workstation\ndeploy:ssh-ed25519 BBBB google-ssh {\"userName\":\"deploy\",\"expireOn\":\"2030-04-01T00:00:00+0000\"}";
        let items = json!([{ "key": "enable-oslogin", "value": "false" }, { "key": "block-project-ssh-keys", "value": "true" }, { "key": "ssh-keys", "value": keys }]);
        objects.stock("instances", "compute/v1/projects/shop/zones/us-central1-a/instances/web", &json!({ "name": "web", "id": "7000", "metadata": { "items": items } }));
    });
    project(shelf, &google_key("shop")?, async |project| {
        let web = Supplier::<Machine>::find(project, Lookup::Id("web")).await?.ok_or("the machine is gone")?;
        let [commented, expiring, new] = KEYS.map(|public| LoginKey { user: "deploy", public });
        let authorities = async || Outcome::Ok([project.key_authority(&web, commented).await?, project.key_authority(&web, expiring).await?, project.key_authority(&web, new).await?]);
        let before = authorities().await?;
        project.change_key(&web, KeyChange::Authorize(new)).await?;
        let authorized = authorities().await?;
        project.change_key(&web, KeyChange::Revoke(new)).await?;
        let refused = project.change_key(&web, KeyChange::Revoke(expiring)).await;
        let without = [KeyAuthority::Machine, KeyAuthority::Shared, KeyAuthority::Guest];
        assert_eq!([before, authorized, authorities().await?], [without, [KeyAuthority::Machine, KeyAuthority::Shared, KeyAuthority::Machine], without]);
        assert!(refused.as_ref().is_err_and(|error| error.refusal().is_some()), "Google Cloud ends an expiring key by itself: {refused:?}");
        Ok(())
    })
}

#[test]
fn a_missing_project_leaves_ssh_key_authority_unresolved() -> Outcome {
    let shelf = Shelf::google(|objects| {
        objects.stock("instances", "compute/v1/projects/shop/zones/us-central1-a/instances/web", &json!({ "name": "web", "id": "7000", "zone": "zones/us-central1-a" }));
    });
    project(shelf, &google_key("shop")?, async |project| {
        let machines: &dyn Supplier<Machine> = project;
        let web = machines.read(Lookup::Id("web")).await?.ok_or("the machine is gone")?;
        let authority = project.key_authority(&web, LoginKey { user: "deploy", public: "ssh-ed25519 AAAA" }).await;
        assert!(authority.is_err_and(|error| error.status() == Some(StatusCode::NOT_FOUND)), "nobody knows whether the project governs its logins");
        Ok(())
    })
}

#[test]
fn a_project_with_os_login_takes_the_key_into_the_account_and_names_its_user() -> Outcome {
    const GOVERNED: Answers = Answers(|request| {
        const SERVER: &str = "/compute/v1/projects/shop/zones/us-central1-a/instances";
        let governed = || json!({ "items": [{ "key": "enable-oslogin", "value": "TRUE" }] });
        let body = str::from_utf8(request.body()).ok().and_then(|body| body.parse::<Value>().ok()).unwrap_or_default();
        match (request.method(), request.uri().path()) {
            (&Method::GET, "/compute/v1/projects/shop") => Some(json!({ "commonInstanceMetadata": governed() })),
            (&Method::GET, "/compute/v1/projects/shop/zones/us-central1-a/machineTypes/e2-small") => Some(json!({ "name": "e2-small", "guestCpus": 2, "memoryMb": 2_048 })),
            (&Method::POST, "/v1/users/deploy@shop.iam.gserviceaccount.com:importSshPublicKey") => (body == json!({ "key": "ssh-ed25519 AAAA web" })).then(|| json!({})),
            (&Method::GET, "/v1/users/deploy@shop.iam.gserviceaccount.com/loginProfile") => Some(json!({
                "name": "7",
                "posixAccounts": [{ "username": "windows", "primary": true, "systemId": "1" }, { "username": "sa_7", "primary": true }, { "username": "former" }],
                "sshPublicKeys": { "1": { "key": "ssh-ed25519 AAAA" } }
            })),
            (&Method::POST, SERVER) => (body.get("metadata") == Some(&governed())).then(|| json!({ "name": "operation-1" })),
            (&Method::GET, path) if path.strip_prefix(SERVER) == Some("/web") =>
                Some(json!({ "name": "web", "id": "7000", "status": "RUNNING", "machineType": "machineTypes/e2-small", "zone": "zones/us-central1-a", "metadata": governed() })),
            _ => None,
        }
    });
    project(GOVERNED, &google_key("shop")?, async |project| {
        let launch = machines::google::Launch { image: "debian".to_owned(), network: Some("global/networks/default".to_owned()), subnetwork: None, external_ip: true, user: "deploy".to_owned() };
        let size = Size::Named("e2-small".to_owned());
        let order = machines::Request { name: "web", size: &size, boot: BootDisk::default(), network: None, public_key: "ssh-ed25519 AAAA web", port: None, launch: &launch };
        let machines: &dyn Supplier<Machine> = project;
        machines.create(order, Uuid::new_v4()).await?;
        let web = machines.read(Lookup::Id("web")).await?.ok_or("the machine is gone")?;
        let users = (project.user(&web, "ssh-ed25519 AAAA another-comment").await?, project.user(&web, "ssh-ed25519 BBBB web").await?);
        assert_eq!(users, (Some("sa_7".to_owned()), None), "the user of a key the account holds, and of one it does not");
        Ok(())
    })
}
