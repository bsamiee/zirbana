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
    let Parts { accounts, store, post, desk, letters, host, index, bound, grants } = Parts::new();
    let hosted = azure::flexible_server("data-team", "westus2", "accounts", "GeneralPurpose", "Standard_D2s_v3");
    let server = instance(ResourceKind::Postgres, "accounts").hosted(hosted).serves((&accounts, &letters));

    let live = environment("production")
        .routes([route(store.select("web")), route(&post).subdomain("mail")])
        .overrides(bound)
        .grants(grants)
        .place(place(&accounts).on(&host))
        .instances(server)
        .ingress(ingress(&host))
        .containers(&index)
        .machines(&host)
        .apps([&accounts, &store, &post, &desk])
        .zone(cloudflare::zone("example.com"));
    let preview = environment("preview").containers(index).apps([&accounts, &store]);

    backend("studio")
        .environments([live, preview])
        .local(local().instances(shared([&accounts, &store])))
        .apps([store, accounts, post, desk])
        .hosted(aws::object_storage("eu-west-1"))
        .state(cloudflare::r2("studio-state"))
}
