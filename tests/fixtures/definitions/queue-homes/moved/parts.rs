use zirbana_declarations::{
    App, Container, Extension, Instance, Machine, Process, ProcessRun, Queue, ResourceKind, Unnamed, app, aws, container, instance, join, machine, node, postgres, queue, receive, secret, setting,
};

pub struct Parts {
    pub accounts: App,
    pub store: App,
    pub post: App,
    pub letters: Queue,
    pub host: Machine,
    pub index: Container,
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

        let letters = queue("letters");
        let post = app("mail", node("./apps/mail")).settings("region", store.select(&area)).resources("letters", receive(&letters));
        let index = container("search", "busybox:1.37.0").env("REGION", area).env("TOKEN", secret("SEARCH_TOKEN")).env("SOURCE", store.select(&main).url());
        let host = machine("primary", aws::ec2("c8g.large", "us-east-1").zone("us-east-1a"));
        Self { accounts, store, post, letters, host, index }
    }
}

pub fn shared<'app>(serves: impl IntoIterator<Item = &'app App>) -> Instance { instance(ResourceKind::Postgres, "development").serves(serves) }
