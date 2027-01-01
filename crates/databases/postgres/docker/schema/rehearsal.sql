create schema "schema rehearsal";

-- --- [TYPES] ---------------------------------------------------------------------------

create type "schema rehearsal".blocks as enum ('nothing', 'writes', 'reads-and-writes');
create type "schema rehearsal".work as enum ('definition', 'scan', 'build', 'rewrite', 'backfill');

create table "schema rehearsal".relation (
    oid       oid primary key,
    name      text not null,
    filenode  oid not null,
    is_index  boolean not null,
    ancestors oid[] not null
);

-- --- [OPERATIONS] ----------------------------------------------------------------------

create procedure "schema rehearsal".add_partitions(hidden jsonb) language plpgsql as $$
begin
    execute coalesce((
        select string_agg(format('create table "schema rehearsal".%I partition of %s %s', md5(concat(parent, bound)), parent, bound), '; ')
        from jsonb_each(hidden) h(parent, bounds) cross join jsonb_array_elements_text(bounds) bound where not exists (select from pg_inherits where inhparent = parent::regclass)), '');
end $$;

create procedure "schema rehearsal".open_step() begin atomic
    select pg_stat_force_next_flush();
    delete from "schema rehearsal".relation;
    insert into "schema rehearsal".relation
    select c.oid, format('%I.%I', nspname, relname), relfilenode, relkind in ('i', 'I'),
        array(select relid from pg_partition_ancestors(c.oid) with ordinality a(relid, distance) order by distance desc)
    from pg_class c join pg_namespace n on n.oid = relnamespace where relkind in ('r', 'p', 'm', 'v', 'i', 'I') and nspname <> 'information_schema' and not starts_with(nspname, 'pg_');
end;

create function "schema rehearsal".effects(outside_transaction jsonb) returns jsonb begin atomic
    with locked as (
        select coalesce(indrelid, l.relation) as oid, max(case mode when 'AccessExclusiveLock' then 'reads-and-writes' else 'writes' end::"schema rehearsal".blocks) as blocks
        from pg_locks l left join pg_index on indexrelid = l.relation and indexrelid in (select oid from "schema rehearsal".relation)
        where pid = pg_backend_pid() and granted and mode in ('ShareLock', 'ShareRowExclusiveLock', 'ExclusiveLock', 'AccessExclusiveLock') group by 1
    ), worked(oid, name, blocks, work) as (
        select coalesce((select oid from unnest(ancestors) with ordinality a(oid, depth) join locked using (oid) order by depth limit 1), r.oid), name, blocks, case
            when relfilenode <> filenode then 'rewrite'
            when exists (
                select from pg_index join pg_class i on i.oid = indexrelid where indrelid = r.oid and i.relfilenode <> 0
                    and i.relfilenode not in (select filenode from "schema rehearsal".relation)) then 'build'
            when pg_stat_get_xact_numscans(r.oid) > 0 then 'scan' else 'definition' end::"schema rehearsal".work
        from locked join "schema rehearsal".relation r using (oid) left join pg_class using (oid) where not is_index
        union all select null, format('%I.%I', nspname, relname), 'nothing', 'build' from pg_class c join pg_namespace n on n.oid = relnamespace
        where outside_transaction = '[]' and relkind = 'm' and relispopulated and not starts_with(nspname, 'pg_') and c.oid not in (select oid from "schema rehearsal".relation)
        union all select oid, name, e.blocks, e.work
        from jsonb_to_recordset(outside_transaction) e(relation text, blocks "schema rehearsal".blocks, work "schema rehearsal".work) join "schema rehearsal".relation on name = e.relation
    ), effect(relation, blocks, work) as (
        select coalesce(r.name, w.name), max(blocks), case when max(blocks) > 'nothing' then greatest(max(work), least('scan', max(max(work)) over ())) else max(work) end
        from worked w left join "schema rehearsal".relation r using (oid) group by 1
    )
    select coalesce(jsonb_agg(to_jsonb(effect) order by relation), '[]') from effect where not starts_with(relation, '"schema rehearsal".');
end;
