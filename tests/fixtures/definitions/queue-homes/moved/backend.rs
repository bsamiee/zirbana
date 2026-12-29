---
[package]
edition = "2024"

[dependencies]
zirbana-declarations = { path = "../../../../../crates/definition/declarations" }
---

mod parts;

use zirbana_declarations::{Backend, ResourceKind, aws, azure, backend, cloudflare, environment, ingress, instance, local, place, route};

use crate::parts::{Parts, shared};

fn main() -> Backend {
    let Parts { accounts, store, post, letters, host, index } = Parts::new();
    let hosted = azure::flexible_server().size("Standard_D2s_v3").tier("GeneralPurpose").region("westus2").resource_group("accounts").subscription("data-team");
    let server = instance(ResourceKind::Postgres, "accounts").hosted(hosted).serves([&accounts]).serves([&letters]);

    let live = environment("production")
        .routes([route(store.select("web"))])
        .place([place(&accounts).on([&host])])
        .instances([server])
        .ingress(ingress(&host))
        .containers([index])
        .machines([&host])
        .apps([&accounts, &store, &post])
        .zone(cloudflare::zone("example.com"));

    backend("studio")
        .environments([live])
        .local(local().instances([shared([&accounts, &store])]))
        .apps([store, accounts, post])
        .hosted([aws::object_storage().region("eu-west-1")])
        .state(cloudflare::r2("studio-state"))
}
