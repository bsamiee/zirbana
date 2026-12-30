granted_by(template) as (
    select case when current_setting('server_version_num')::int >= 190000 then '%2$s GRANTED BY %1$s CASCADE'
                else format('SET LOCAL ROLE %%1$s; %%2$s CASCADE; SET LOCAL ROLE %s', replace(quote_ident(current_user), '%', '%%')) end
)
