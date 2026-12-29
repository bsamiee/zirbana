---
[package]
edition = "2024"

[dependencies]
zirbana-declarations = { path = "../../../../../crates/definition/declarations" }
---

use zirbana_declarations::{Process, app, aws, backend, cache, container, daemon, environment, instance, machine, node, postgres, queue, receive, route, setting};

fn main() {
    let (db, region) = (postgres(), setting("eu"));
    let crm = app("crm", node("crm")).resource("db", &db).process("web", Process::new().port(3000)).setting("region", &region);

    let refused = (
        cache().read_url(),
        db.structure(),
        crm.select("web").port().len(),
        crm.select(&crm),
        crm.setting("limit", 0.5),
        node("site").env("URL", db.pool_url()),
        container("search").env("URL", &db),
        container("search").replicas(2),
        route(Process::new().port(3000)),
        receive(&db),
        queue().database(queue()),
        daemon("sync").after(["daemon:net"]),
        instance("postgres", "jobs"),
        environment("production").containers([Process::new()]),
        backend("studio").apps([machine("primary", aws::ec2())]),
        Process::new().command(["node"]),
    );
}
