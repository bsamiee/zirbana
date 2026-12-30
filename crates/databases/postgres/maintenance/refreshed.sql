select string_agg(format('COMMENT ON TABLE %s IS %L', partition, jsonb_set(mark, '{refreshed}', coalesce(mark -> 'refreshed', '[]') || $1)), '; ')
from jsonb_array_elements($2) name cross join lateral to_regclass(format('%I.%I', name ->> 'schema', name ->> 'name')) partition
cross join lateral (select obj_description(partition, 'pg_class')::jsonb) comment(mark) having count(partition) > 0
