use zirbana_declarations::{
    App, Container, Extension, Grant, Instance, Machine, Override, Process, ProcessRun, Queue, ResourceKind, Unnamed, app, aws, bucket, container, grant, granted, instance, join, json, machine, node,
    override_, postgres, queue, receive, secret, setting, tree,
};

// --- [TYPES] ---------------------------------------------------------------------------

pub struct Parts {
    pub accounts: App,
    pub store: App,
    pub post: App,
    pub desk: App,
    pub letters: Queue,
    pub host: Machine,
    pub index: Container,
    pub bound: Override,
    pub grants: [Grant; 2],
}

impl Parts {
    pub fn new() -> Self {
        let main = postgres();
        let archive = postgres().structure("./sql/warehouse");
        let books = postgres()
            .settings("work_mem", 4096)
            .settings("statement_timeout", "2s")
            .settings("jit", false)
            .extensions(("btree_gin", Extension::version("vector", "0.8.7")))
            .structure("./sql/ledger");
        let bills = queue("invoices").database(&main);
        let accounts = app("billing", node("./apps/billing"))
            .processes("work", Process::new().port(4000).entry(["work.js"]))
            .resources("imports", queue(Unnamed).database(&archive))
            .resources("invoices", receive(&bills).database(&books))
            .resources("warehouse", archive)
            .resources("ledger", books);

        let (area, work) = (setting("eu"), accounts.select("work"));
        let store = app("shop", node("./apps/shop").env("MODE", "standard"))
            .processes("fill", Process::new().run(ProcessRun::seed(&main)))
            .processes("web", Process::new().port(3000))
            .settings("beta", false)
            .settings("retries", 3)
            .settings("region", &area)
            .env("TITLE", join!(&area, " at ", work.host(), ":", work.port()))
            .env("DATABASE_URL", main.pool_url())
            .resources("billing", work)
            .resources("invoices", bills)
            .resources("db", &main);

        let letters = queue("letters").message(json!({ "type": "object", "required": ["to"], "properties": { "to": { "type": "string" } } }));
        let post = app("mail", node("./apps/mail")).settings("region", store.select(&area)).resources("letters", receive(&letters));
        let (ledger, media, release) = (postgres(), bucket("media"), 3);
        let audited = granted::database("audit/production/app:books/database:db");
        let desk = app("desk", node("./apps/desk"))
            .resources("mail", &post)
            .resources("ledger", &ledger)
            .resources("files", &media)
            .settings("token", secret("DESK_TOKEN"))
            .env("RELEASE", format!("/v{release:03}"))
            .env("PORT", join!(ledger.port()))
            .env("AUDIT_URL", audited.read_url())
            .env("CONFIG", json(tree!({ "none": null, "half": 0.5, "hosts": [ledger.host(), "b", 2, join!(ledger.host(), "/", ledger.database())], "empty": {}, "list": [] })));
        let bound = override_(&desk).resources("ledger", audited);
        let grants = [grant(&main, "audit/production"), grant(desk.select(&media), "reports/production")];
        let index = container("search", "busybox:1.37.0").env("REGION", area).env("TOKEN", secret("SEARCH_TOKEN")).env("SOURCE", store.select(&main).url());
        let index = index.env("MEDIA_TLS", desk.select(&media).tls());
        let host = machine("primary", aws::ec2("c8g.large", "us-east-1").zone("us-east-1a"));
        Self { accounts, store, post, desk, letters, host, index, bound, grants }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn shared<'app>(serves: impl IntoIterator<Item = &'app App>) -> Instance { instance(ResourceKind::Postgres, "development").serves(serves) }
