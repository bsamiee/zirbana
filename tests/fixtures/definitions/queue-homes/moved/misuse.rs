---
[package]
edition = "2024"

[dependencies]
zirbana-declarations = { path = "../../../../../crates/definition/declarations" }
---

use zirbana_declarations::{
    Container, Extension, Node, Postgres, Process, ResourceKind, Unnamed, app, aws, backend, base64, cache, container, daemon, disk, environment, grant, granted, instance, join, json, k3s, local_value, machine,
    node, override_, postgres, queue, receive, route, secret, setting, ssh, tree,
};

fn main() {
    let (db, region, name) = (postgres(), setting("eu"), String::from("TOKEN"));
    let crm = app("crm", node("crm")).resources("db", &db).processes("web", Process::new().port(3000)).settings("region", &region);

    let accepted = (
        node("site").env("LABEL", join!(&region, " on ", db.host(), ":", db.port())),
        node("site").env("CONFIG", json(tree!({ "hosts": [db.host(), "localhost"], "region": &region, "retries": 3, "proxy": null }))),
        node("site").secrets("NPM_TOKEN", local_value(secret(Unnamed), "none")),
        container("search", "busybox:1.37.0").env("KEY", base64(secret(&name))).env("URL", join!(db.url(), "?mode=ro")).after((&crm, daemon("sync", "sync"))),
        crm.clone().settings("token", secret(Unnamed)).settings("title", setting(secret(name))),
        override_(&crm).resources("db", granted::database("studio/production/app:books/database:db")),
        node("site").env("LEDGER", granted::database("studio/production/app:books/database:db").host()),
        k3s("v1.37.4+k3s1", machine("primary", ssh("203.0.113.7"))).settings("disable", ["traefik", "servicelb"]).settings("flannel-backend", "none"),
        instance(ResourceKind::Postgres, "main").serves((&crm, queue("jobs"), queue(Unnamed))),
    );

    let refused = (
        cache().read_url(),
        granted::bucket("studio/production/bucket:media").pool_url(),
        override_(&crm).resources("db", granted::machine("studio/production/machine:web")),
        node("site").env("LEDGER", granted::database("studio/production/app:books/database:db").password()),
        db.structure(),
        crm.select("web").port().len(),
        crm.select(&crm),
        crm.settings("limit", 0.5),
        json(tree!({ "db": &db })),
        container("search", "busybox:1.37.0").env("URL", &db),
        container("search", "busybox:1.37.0").replicas(2),
        container("search"),
        disk("data"),
        ssh(),
        aws::ec2("c8g.large"),
        grant(&db),
        Extension::version("vector"),
        route(Process::new().port(3000)),
        receive(&db),
        receive(queue(Unnamed)),
        queue("jobs").database(queue("mail")),
        daemon("sync", ["sync"]).after(["daemon:net"]),
        daemon("sync", ["sync"]).after((&crm, &db)),
        instance("postgres", "jobs"),
        environment("production").containers([Process::new()]),
        backend("studio").apps([machine("primary", ssh("203.0.113.7"))]),
        Process::new().command(["node"]),
    );
}

fn refused_change_of_a_granted_object() -> Postgres { granted::database("studio/production/app:books/database:db").queries("./queries") }

fn refused_output() -> Node { node("site").env("URL", postgres().pool_url()) }

fn refused_join() -> Node { node("site").env("URL", join!("postgres://", postgres().password())) }

fn refused_data() -> Node { node("site").env("CONFIG", json(tree!({ "replicas": [{ "url": postgres().url() }] }))) }

fn refused_setting() -> Node { node("site").env("TOKEN", &setting(secret(Unnamed))) }

fn refused_unnamed_secret() -> Container { container("search", "busybox:1.37.0").env("TOKEN", secret(Unnamed)) }

fn refused_unnamed_secret_in_a_local_value() -> Container { container("search", "busybox:1.37.0").env("TOKEN", local_value(secret(Unnamed), "none")) }
