do $$
declare
    parent constant regclass := current_setting('partitions.parent');
    owner constant name := (select pg_get_userbyid(relowner) from pg_catalog.pg_class where oid = parent);
    partition constant text := current_setting('partitions.name');
begin
    if not pg_has_role(owner, 'SET') then
        execute format('GRANT %I TO %I WITH SET TRUE, INHERIT TRUE', owner, current_user);
    end if;
    perform set_config('role', owner, true);
    execute format('LOCK TABLE ONLY %s IN SHARE UPDATE EXCLUSIVE MODE', parent);
    if not exists (select from pg_catalog.pg_inherits where inhrelid = to_regclass(partition) and inhparent = parent) then
        execute current_setting('partitions.creation');
        execute coalesce((
            select format('ALTER TABLE %s %s', p.oid::regclass, string_agg(change, ', '))
            from pg_class t join pg_class p on t.oid = parent and p.oid = partition::regclass cross join lateral (
                select 'ENABLE ROW LEVEL SECURITY' where t.relrowsecurity
                union all select 'FORCE ROW LEVEL SECURITY' where t.relforcerowsecurity
                union all select 'REPLICA IDENTITY ' || case t.relreplident when 'f' then 'FULL' when 'n' then 'NOTHING' else 'USING INDEX ' || (
                    select quote_ident(c.relname) from pg_index x join pg_inherits i on i.inhparent = x.indexrelid join pg_index o on o.indexrelid = i.inhrelid and o.indrelid = p.oid join pg_class c on c.oid = o.indexrelid
                    where x.indrelid = t.oid and x.indisreplident) end where t.relreplident <> 'd'
                union all select format('ALTER COLUMN %I SET STATISTICS %s', attname, attstattarget) from pg_attribute where attrelid = t.oid and attnum > 0 and not attisdropped and attstattarget is not null
            ) changes(change) group by p.oid), '');
    end if;
end $$
