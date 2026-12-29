"""Two apps whose queues are homed in different databases."""

from zirbana import app, aws, azure, backend, cloudflare, container, environment, ingress, instance, local, machine, node, place, postgres, queue, receive, route, secret, setting

orders = postgres()
invoices = queue("invoices", database=orders)
ledger = postgres(structure="./sql/ledger", extensions=["btree_gin", {"name": "vector", "version": "0.8.7"}], settings={"jit": False, "statement_timeout": "2s", "work_mem": 4096})
warehouse = postgres(structure="./sql/warehouse")
billing = app(
    "billing",
    node("./apps/billing"),
    resources={"ledger": ledger, "warehouse": warehouse, "invoices": receive(invoices, database=ledger), "imports": queue(database=warehouse)},
    processes={"work": {"entry": ["work.js"], "port": 4000}},
)
region = setting("eu")
shop = app(
    "shop",
    node("./apps/shop", env={"MODE": "standard"}),
    resources={"db": orders, "invoices": invoices, "billing": billing},
    settings={"region": region, "retries": 3, "beta": False},
    env={"DATABASE_URL": orders.pool_url, "TITLE": t"{region} at {billing.processes['work'].host}:{billing.processes['work'].port}"},
    processes={"web": {"port": 3000}, "fill": {"run": {"seed": orders}}},
)
search = container("search", image="busybox:1.37.0", env={"SOURCE": shop.resource(orders).url, "TOKEN": secret("SEARCH_TOKEN"), "REGION": shop.setting(region)})
letters = queue("letters")
mail = app("mail", node("./apps/mail"), resources={"letters": receive(letters)}, settings={"region": shop.setting(region)})
primary = machine("primary", aws.ec2(instance_type="c8g.large", region="us-east-1", zone="us-east-1a"))

production = environment(
    "production",
    primary,
    instance("postgres", "accounts", serves=[billing, letters], hosted=azure.flexible_server(subscription="data-team", region="westus2", resource_group="accounts", tier="GeneralPurpose", size="Standard_D2s_v3")),
    place(billing, on=primary),
    route(shop.processes["web"]),
    ingress(primary),
    search,
    zone=cloudflare.zone("example.com"),
    apps=[billing, shop, mail],
)

project = backend(
    "studio", billing, local(instance("postgres", "development", serves=[billing, shop])), shop, mail, production, state=cloudflare.r2("studio-state"), hosted=[aws.object_storage(region="eu-west-1")]
)
