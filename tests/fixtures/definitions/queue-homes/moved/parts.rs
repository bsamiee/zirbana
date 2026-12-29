use zirbana_declarations::{
    App, Container, Extension, Instance, Machine, Process, ProcessRun, Queue, ResourceKind, app, aws, container, instance, join, machine, node, postgres, queue, receive, secret, setting,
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
            .extensions(["btree_gin"])
            .extensions([Extension::new("vector", "0.8.7")])
            .structure("./sql/ledger");
        let bills = queue().database(&main).name("invoices");
        let accounts = app("billing", node("./apps/billing"))
            .process("work", Process::new().port(4000).entry(["work.js"]))
            .resource("imports", queue().database(&archive))
            .resource("invoices", receive(&bills).database(&books))
            .resource("warehouse", archive)
            .resource("ledger", books);

        let (area, work) = (setting("eu"), accounts.select("work"));
        let store = app("shop", node("./apps/shop").env("MODE", "standard"))
            .process("fill", Process::new().run(ProcessRun::seed(&main)))
            .process("web", Process::new().port(3000))
            .setting("beta", false)
            .setting("retries", 3)
            .setting("region", &area)
            .env("TITLE", join!(&area, " at ", work.host(), ":", work.port()))
            .env("DATABASE_URL", main.pool_url())
            .resource("billing", work)
            .resource("invoices", bills)
            .resource("db", &main);

        let letters = queue().name("letters");
        let post = app("mail", node("./apps/mail")).setting("region", store.select(&area)).resource("letters", receive(&letters));
        let index = container("search").env("REGION", area).env("TOKEN", secret("SEARCH_TOKEN")).env("SOURCE", store.select(&main).url()).image("busybox:1.37.0");
        let host = machine("primary", aws::ec2().zone("us-east-1a").region("us-east-1").instance_type("c8g.large"));
        Self { accounts, store, post, letters, host, index }
    }
}

pub fn shared<'app>(serves: impl IntoIterator<Item = &'app App>) -> Instance { instance(ResourceKind::Postgres, "development").serves(serves) }
