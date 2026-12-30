select jsonb_build_object('partition', jsonb_build_object('schema', n.nspname, 'name', c.relname), 'parent', parent, 'is_attached', c.relispartition)
from pg_description d join pg_class c on d.classoid = 'pg_class'::regclass and c.oid = d.objoid and d.objsubid = 0 join pg_namespace n on n.oid = c.relnamespace
cross join lateral (select case when d.description is json object then d.description::jsonb -> 'retired_from' end) retirement(parent)
where parent is not null order by c.oid
