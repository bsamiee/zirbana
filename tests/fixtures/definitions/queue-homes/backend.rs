#!/usr/bin/env -S cargo -Zscript
---
[package]
edition = "2024"

[dependencies]
zirbana-declarations = { path = "../../../../crates/definition/declarations" }
---

use zirbana_declarations::{
    Backend, Extension, Process, ProcessRun, ResourceKind, app, aws, azure, backend, cloudflare, container, environment, ingress, instance, join, local, machine, node, place, postgres, queue,
    receive, route, secret, setting,
};

fn main() -> Backend {
    let orders = postgres();
    let invoices = queue().name("invoices").database(&orders);
    let ledger = postgres()
        .structure("./sql/ledger")
        .extensions(["btree_gin"])
        .extensions([Extension::new("vector", "0.8.7")])
        .settings("jit", false)
        .settings("statement_timeout", "2s")
        .settings("work_mem", 4096);
    let warehouse = postgres().structure("./sql/warehouse");
    let billing = app("billing", node("./apps/billing"))
        .resource("ledger", &ledger)
        .resource("warehouse", &warehouse)
        .resource("invoices", receive(&invoices).database(&ledger))
        .resource("imports", queue().database(&warehouse))
        .process("work", Process::new().entry(["work.js"]).port(4000));
    let work = billing.select("work");
    let region = setting("eu");
    let shop = app("shop", node("./apps/shop").env("MODE", "standard"))
        .resource("db", &orders)
        .resource("invoices", &invoices)
        .resource("billing", &billing)
        .setting("region", &region)
        .setting("retries", 3)
        .setting("beta", false)
        .env("DATABASE_URL", orders.pool_url())
        .env("TITLE", join!(&region, " at ", work.host(), ":", work.port()))
        .process("web", Process::new().port(3000))
        .process("fill", Process::new().run(ProcessRun::seed(&orders)));
    let search = container("search")
        .image("busybox:1.37.0")
        .env("SOURCE", shop.select(&orders).url())
        .env("TOKEN", secret("SEARCH_TOKEN"))
        .env("REGION", shop.select(&region));
    let letters = queue().name("letters");
    let mail = app("mail", node("./apps/mail")).resource("letters", receive(&letters)).setting("region", shop.select(&region));
    let primary = machine("primary", aws::ec2().instance_type("c8g.large").region("us-east-1").zone("us-east-1a"));
    let hosted = azure::flexible_server().subscription("data-team").region("westus2").resource_group("accounts").tier("GeneralPurpose").size("Standard_D2s_v3");

    let production = environment("production")
        .machines([&primary])
        .instances([instance(ResourceKind::Postgres, "accounts").serves([&billing]).serves([&letters]).hosted(hosted)])
        .place([place(&billing).on([&primary])])
        .routes([route(shop.select("web"))])
        .ingress(ingress(&primary))
        .containers([search])
        .zone(cloudflare::zone("example.com"))
        .apps([&billing, &shop, &mail]);
    let development = local().instances([instance(ResourceKind::Postgres, "development").serves([&billing, &shop])]);

    backend("studio")
        .apps([billing, shop, mail])
        .environments([production])
        .local(development)
        .state(cloudflare::r2("studio-state"))
        .hosted([aws::object_storage().region("eu-west-1")])
}
