"""Declarations of the definition beside this file."""

from zirbana import App, app, aws, bucket, container, grant, granted, Instance, instance, json, machine, node, override, postgres, queue, receive, secret, setting

main = postgres()
archive = postgres(structure="./sql/warehouse")
books = postgres(settings={"work_mem": 4096, "statement_timeout": "2s", "jit": False}, extensions=["btree_gin", {"version": "0.8.7", "name": "vector"}], structure="./sql/ledger")
bills = queue("invoices", database=main)
accounts = app(
    "billing",
    node("./apps/billing"),
    processes={"work": {"port": 4000, "entry": ("work.js",)}},
    resources={"imports": queue(database=archive), "invoices": receive(bills, database=books), "warehouse": archive, "ledger": books},
)
area = setting("eu")
store = app(
    "shop",
    node("./apps/shop", env={"MODE": "standard"}),
    processes={"fill": {"run": {"seed": main}}, "web": {"port": 3000}},
    settings={"beta": False, "retries": 3, "region": area},
    env={"TITLE": t"{area} at {accounts.processes['work'].host}:{accounts.processes['work'].port}", "DATABASE_URL": main.pool_url},
    resources={"billing": accounts.processes["work"], "invoices": bills, "db": main},
)
letters = queue("letters", message={"type": "object", "required": ["to"], "properties": {"to": {"type": "string"}}})
post = app("mail", node("./apps/mail"), settings={"region": store.setting(area)}, resources={"letters": receive(letters)})
ledger, media, release = postgres(), bucket("media"), 3
audited = granted.database("audit/production/app:books/database:db")
desk = app(
    "desk",
    node("./apps/desk"),
    resources={"mail": post, "ledger": ledger, "files": media},
    settings={"token": secret("DESK_TOKEN")},
    env={
        "RELEASE": f"/v{release:03}",
        "PORT": t"{ledger.port}",
        "AUDIT_URL": audited.read_url,
        "CONFIG": json({"none": None, "half": 0.5, "hosts": [ledger.host, "b", 2, t"{ledger.host}/{ledger.database}"], "empty": {}, "list": []}),
    },
)
bound = override(desk, resources={"ledger": audited})
grants = (grant(main, to=["audit/production"]), grant(desk.resource(media), to=["reports/production"]))
index = container("search", env={"REGION": area, "TOKEN": secret("SEARCH_TOKEN"), "SOURCE": store.resource(main).url, "MEDIA_TLS": desk.resource(media).tls}, image="busybox:1.37.0")
host = machine("primary", aws.ec2(zone="us-east-1a", region="us-east-1", instance_type="c8g.large"))


def shared(*serves: App) -> Instance:
    """Group databases of the apps on one local server."""
    return instance("postgres", "development", serves=serves)
