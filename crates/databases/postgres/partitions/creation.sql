do $$
declare
    parent constant regclass := current_setting('partitions.parent');
    partition constant text := current_setting('partitions.name');
    owner constant name := (select pg_get_userbyid(relowner) from pg_catalog.pg_class where oid = parent);
begin
    if not pg_has_role(owner, 'SET') then
        execute format('GRANT %I TO %I WITH SET TRUE, INHERIT TRUE', owner, current_user);
    end if;
    perform set_config('role', owner, true);
    execute format('LOCK TABLE ONLY %s IN SHARE UPDATE EXCLUSIVE MODE', parent);
    if not exists (select from pg_catalog.pg_inherits where inhrelid = to_regclass(partition) and inhparent = parent) then
        execute current_setting('partitions.creation');
        execute coalesce((
            select format('ALTER TABLE %s %s', partition, string_agg(change, ', ')) from pg_catalog.pg_class cross join lateral (
                select 'ENABLE ROW LEVEL SECURITY' where relrowsecurity
                union all select 'FORCE ROW LEVEL SECURITY' where relforcerowsecurity
                union all select format('ALTER COLUMN %I SET STATISTICS %s', attname, attstattarget) from pg_catalog.pg_attribute where attrelid = parent and attstattarget >= 0 and not attisdropped
                union all select 'REPLICA IDENTITY ' || case relreplident when 'f' then 'FULL' when 'n' then 'NOTHING' else 'USING INDEX ' || (
                    select quote_ident(c.relname) from pg_catalog.pg_index i join pg_catalog.pg_inherits on inhparent = i.indexrelid join pg_catalog.pg_class c on c.oid = inhrelid
                    join pg_catalog.pg_index own on own.indexrelid = c.oid where i.indrelid = parent and i.indisreplident and own.indrelid = partition::regclass) end where relreplident <> 'd'
            ) changes(change) where oid = parent having count(*) > 0), '');
    end if;
end $$
