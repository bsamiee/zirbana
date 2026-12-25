with recursive unenforced(relation) as (
    select ftrelid from pg_catalog.pg_foreign_table
    union select i.inhparent from unenforced u join pg_catalog.pg_inherits i on i.inhrelid = u.relation
)
select (select coalesce(jsonb_object_agg(described.oid, jsonb_build_object('schema', n.nspname, 'name', t.typname)), '{}')
        from unnest($1) described(oid) join pg_catalog.pg_type t on t.oid = pg_basetype(described.oid) join pg_catalog.pg_namespace n on n.oid = t.typnamespace),
       array(select (a.attrelid, a.attnum)
             from unnest($2, $3) origin(relation, attribute)
             join pg_catalog.pg_class r on r.oid = origin.relation
             join pg_catalog.pg_attribute a on a.attrelid = r.oid and a.attnum = origin.attribute
             where a.attnotnull and not r.relhasrules and r.oid not in (select relation from unenforced) and not exists (
                 select from pg_catalog.pg_constraint c
                 where c.conrelid = r.oid and c.contype = 'n' and a.attnum = any(c.conkey) and (not c.convalidated or c.connoinherit and r.relhassubclass)))
