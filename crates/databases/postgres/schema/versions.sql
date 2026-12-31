create table schema_versions.version (
    digest     text primary key,
    applied_at timestamptz not null default now(),
    interface  jsonb not null,
    basis      text not null,
    approved   jsonb not null,
    kept_for   jsonb not null
);

create table schema_versions.column_rename (
    relation   regclass,
    former     text not null,
    current    text,
    conversion jsonb,
    is_filled  boolean not null,
    primary key (relation, current)
);

create table schema_versions.backfill (
    relation regclass primary key,
    columns  jsonb not null,
    file     oid not null,
    blocks   bigint not null,
    position bigint not null,
    filled   bigint not null
);

create table schema_versions.exclusion (
    object text primary key
);

create view schema_versions.renamed_table as
    select r.relation, (
        select p.prosrc from pg_trigger g join pg_proc p on p.oid = g.tgfoid
        where g.tgrelid = r.relation and g.tgname = '~ renamed columns' and not exists (
            select from (select relid from pg_partition_tree(r.relation) union select r.relation) t
            left join pg_trigger held on held.tgrelid = t.relid and held.tgfoid = g.tgfoid where held.tgenabled is distinct from 'A')
    ) as body, json_agg(to_jsonb(r) - 'relation' order by current) as columns
    from schema_versions.column_rename r join pg_class c on c.oid = r.relation group by r.relation;

create procedure schema_versions.rename_columns(target regclass, columns jsonb, body text) language plpgsql as $$
declare
    routine text := coalesce((select tgfoid::regproc::text from pg_trigger where tgrelid = target and tgname = '~ renamed columns'), format('schema_versions.columns_%s', md5(concat(target::oid, target))));
begin
    delete from schema_versions.backfill where relation = target or relation in (select relid from pg_partition_tree(target));
    delete from schema_versions.column_rename where relation = target;
    insert into schema_versions.column_rename select target, c.* from jsonb_to_recordset(columns) c(former text, current text, conversion jsonb, is_filled boolean);
    execute format(case when body is null then 'drop function if exists %s() cascade'
        else 'create or replace function %s() returns trigger language plpgsql security definer set search_path = '''' as %L' end, routine, body);
    if (select t.body is distinct from rename_columns.body from schema_versions.renamed_table t where t.relation = target) then
        execute format('create or replace trigger "~ renamed columns" before insert or update on %s for each row execute function %s()', target, routine);
        execute format('alter table %s enable always trigger "~ renamed columns"', target);
    end if;
end $$;

create function schema_versions.exchange_privileges(target text, columns text, held aclitem[], granted aclitem[]) returns void language plpgsql as $$
declare
    statement text;
begin
    for statement in
        select format('REVOKE ALL %s ON %s FROM %s', columns, target, case grantee when 0 then 'PUBLIC' else grantee::regrole::text end) from aclexplode(held) where grantee <> grantor
        union all
        select format('GRANT %s %s ON %s TO %s', privilege_type, columns, target, case grantee when 0 then 'PUBLIC' else grantee::regrole::text end) || case when is_grantable then ' WITH GRANT OPTION' else '' end
        from aclexplode(granted) where grantee <> grantor
    loop
        execute statement;
    end loop;
end $$;

create procedure schema_versions.copy_privileges(source regclass, target regclass, columns jsonb) language sql as $$
    select schema_versions.exchange_privileges(format('TABLE %s', target), null, coalesce(t.relacl, acldefault('r', t.relowner)), coalesce(s.relacl, acldefault('r', s.relowner)))
    from pg_class s, pg_class t where s.oid = source and t.oid = target and source <> target;
    select schema_versions.exchange_privileges(format('TABLE %s', target), format('(%I)', t.attname), t.attacl, s.attacl)
    from jsonb_each_text(columns) shown(name, held) join pg_attribute s on s.attrelid = source and quote_ident(s.attname) = held
    join pg_attribute t on t.attrelid = target and quote_ident(t.attname) = name where s.attacl is not null
$$;

create procedure schema_versions.copy_privileges(source regprocedure, target regprocedure) language sql as $$
    select schema_versions.exchange_privileges(format('ROUTINE %s', target), null, coalesce(t.proacl, acldefault('f', t.proowner)), coalesce(s.proacl, acldefault('f', s.proowner)))
    from pg_proc s, pg_proc t where s.oid = source and t.oid = target
$$;
