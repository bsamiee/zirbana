create schema "schema rehearsal";

create table "schema rehearsal".origin as
    select c.oid, format('%I.%I', n.nspname, c.relname) as name from pg_class c join pg_namespace n on n.oid = c.relnamespace
    where c.relkind in ('r', 'p', 'm', 'v') and n.nspname <> 'information_schema' and not starts_with(n.nspname, 'pg_');

create table "schema rehearsal".relation (
    oid       oid primary key,
    name      text not null,
    filenode  oid not null,
    is_index  boolean not null,
    ancestors oid[] not null
);

create procedure "schema rehearsal".add_partitions(hidden jsonb) language plpgsql as $$
declare
    missing record;
begin
    for missing in
        select parent::regclass as parent, bound, row_number() over () as number from jsonb_each(hidden) h(parent, bounds) cross join jsonb_array_elements_text(bounds) bound
        where not exists (select from pg_inherits where inhparent = parent::regclass)
    loop
        execute format('create table "schema rehearsal".%I partition of %s %s', concat('partition ', missing.number), missing.parent, missing.bound);
    end loop;
end $$;

create procedure "schema rehearsal".open_step() language sql begin atomic
    select pg_stat_force_next_flush();
    delete from "schema rehearsal".relation;
    insert into "schema rehearsal".relation
        select c.oid, format('%I.%I', n.nspname, c.relname), c.relfilenode, c.relkind in ('i', 'I'), array(select relid from pg_partition_ancestors(c.oid) with ordinality ancestor(relid, distance) order by distance desc)
        from pg_class c join pg_namespace n on n.oid = c.relnamespace where c.relkind in ('r', 'p', 'm', 'v', 'i', 'I') and n.nspname <> 'information_schema' and not starts_with(n.nspname, 'pg_');
end;

create function "schema rehearsal".effects(outside_transaction jsonb) returns jsonb language sql begin atomic
    with locked as (
        select coalesce(x.indrelid, l.relation) as oid, case when bool_or(mode = 'AccessExclusiveLock') then 3 else 2 end as blocks
        from pg_locks l left join pg_index x on x.indexrelid = l.relation and x.indexrelid in (select oid from "schema rehearsal".relation)
        where pid = pg_backend_pid() and granted and mode in ('ShareLock', 'ShareRowExclusiveLock', 'ExclusiveLock', 'AccessExclusiveLock') group by 1
    ), worked(name, oid, blocks, work) as (
        select r.name, coalesce((select oid from unnest(r.ancestors) with ordinality ancestor(oid, depth) join locked using (oid) order by depth limit 1), r.oid), l.blocks, case
            when c.relfilenode <> r.filenode then 4
            when exists (select from pg_index x join pg_class i on i.oid = x.indexrelid where x.indrelid = r.oid and i.relfilenode <> 0 and i.relfilenode not in (select filenode from "schema rehearsal".relation)) then 3
            when pg_stat_get_xact_numscans(r.oid) > 0 then 2 else 1 end
        from locked l join "schema rehearsal".relation r using (oid) left join pg_class c using (oid) where not r.is_index
        union all select format('%I.%I', n.nspname, c.relname), null, 1, 3 from pg_class c join pg_namespace n on n.oid = c.relnamespace
        where outside_transaction = '[]' and c.relkind = 'm' and c.relispopulated and not starts_with(n.nspname, 'pg_') and c.oid not in (select oid from "schema rehearsal".relation)
        union all select r.name, r.oid, array_position(array['nothing', 'writes', 'reads-and-writes'], e.blocks), array_position(array['definition', 'scan', 'build', 'rewrite', 'backfill'], e.work)
        from jsonb_to_recordset(outside_transaction) e(relation text, blocks text, work text) join "schema rehearsal".relation r on r.name = e.relation
    ), effect(name, origin, blocks, work) as (
        select coalesce(r.name, w.name), max(o.name), max(blocks), max(work)
        from worked w left join "schema rehearsal".relation r on r.oid = w.oid left join "schema rehearsal".origin o on o.oid = w.oid group by 1
    ), lasting as (
        select name, origin, blocks, case when blocks > 1 then greatest(work, least(2, max(work) over ())) else work end as work from effect
    )
    select coalesce(jsonb_agg(jsonb_build_object('relation', name, 'origin', origin, 'blocks', (array['nothing', 'writes', 'reads-and-writes'])[blocks],
        'work', (array['definition', 'scan', 'build', 'rewrite', 'backfill'])[work]) order by name), '[]')
    from lasting where not starts_with(name, '"schema rehearsal".');
end;
