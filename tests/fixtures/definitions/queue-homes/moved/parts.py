"""Declarations of the definition beside this file."""

from zirbana import App, app, aws, Instance, instance, machine, node, postgres, queue, receive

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
store = app(
    "shop",
    node("./apps/shop", env={"MODE": "standard"}),
    processes={"fill": {"run": {"seed": main}}, "web": {"port": 3000}},
    settings={"beta": False, "retries": 3, "region": "eu"},
    resources={"billing": accounts["processes"]["work"], "invoices": bills, "db": main},
)
letters = queue("letters")
post = app("mail", node("./apps/mail"), resources={"letters": receive(letters)})
host = machine("primary", aws.ec2(zone="us-east-1a", region="us-east-1", instance_type="c8g.large"))


def shared(*serves: App) -> Instance:
    """Group databases of the apps on one local server."""
    return instance("postgres", "development", serves=serves)
