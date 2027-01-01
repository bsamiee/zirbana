select stats_reset as start, jsonb_build_object('db.namespace', datname) as attributes, metric.*
from pg_catalog.pg_stat_database join pg_catalog.pg_database using (datname) cross join lateral (values
    ('postgresql.commits', '{commit}', 'counter', xact_commit::numeric), ('postgresql.rollbacks', '{rollback}', 'counter', xact_rollback),
    ('postgresql.blks_read', '{block}', 'counter', blks_read), ('postgresql.blks_hit', '{block}', 'counter', blks_hit),
    ('postgresql.deadlocks', '{deadlock}', 'counter', deadlocks), ('postgresql.temp.io', 'By', 'counter', temp_bytes),
    ('postgresql.database.connections', '{connection}', 'up_down_counter', greatest(numbackends - (datname = current_database())::integer, 0)),
    ('postgresql.database.transaction_age', '{transaction}', 'gauge', greatest(age(datfrozenxid), 0)), ('postgresql.database.multixact_age', '{multixact}', 'gauge', mxid_age(datminmxid))
) metric(name, unit, instrument, value)
