"""The definition above this folder, written in another order under other names."""

from parts import accounts, bills, host, shared, store
from zirbana import aws, azure, backend, cloudflare, environment, instance, local, place, route

server = instance("postgres", "accounts", hosted=azure.flexible_server(size="Standard_D2s_v3", tier="GeneralPurpose", region="westus2", subscription="data-team"), serves=[accounts, bills])
live = environment("production", route(store["processes"]["web"]), place(accounts["processes"]["work"], on=host), server, host, apps=[accounts, store], zone=cloudflare.zone("example.com"))
project = backend("studio", live, store, local(shared(accounts, store)), accounts, hosted=[aws.object_storage(region="eu-west-1")], state=cloudflare.r2("studio-state"))
