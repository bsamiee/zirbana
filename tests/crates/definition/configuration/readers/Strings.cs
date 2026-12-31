using System.Data.Common;
using System.Text.Json;
using Zirbana;

RelationalDatabaseConnection remote = new("", 1, "", "", "",
    "postgresql://portfolio%40owner:hush%3Adb%3Bpart@primary.example.test:5544/portfolio%2Ddb?options=-c%20search_path%3Dbilling&sslrootcert=system",
    "", "postgresql://readonly:hush%40read@replica.example.test:5546/portfolio%2Ddb?sslmode=verify-ca&application_name=reports+jobs%3D%22night%22&channel_binding=require&unknown=1", true, null);
QueueReceiverConnection local = new("postgres", "", "postgresql://local:@[::1]/portfolio", "uploads", false);
QueueReceiverConnection several = new("postgres", "", "postgresql://one.example.test:5432,two.example.test:5433/shop?user=app&password=hush%26more&target_session_attrs=read-write", "uploads", true);
string[] stated = [(string)remote.ConnectionString, (string)remote.ReadConnectionString, (string)local.PoolConnectionString, (string)several.PoolConnectionString];
Console.Write(JsonSerializer.Serialize(stated.Select(text =>
{
    DbConnectionStringBuilder parsed = new() { ConnectionString = text };
    return parsed.Keys.Cast<string>().ToDictionary(key => key.ToLowerInvariant(), key => parsed[key]);
})));
