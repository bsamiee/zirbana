using System.Text.Json;

// --- [ENTRY_POINTS] --------------------------------------------------------------------

if (args is ["engine", var directory, var operation, .. var arguments]) return await Commands.RunAsync(directory, operation, arguments);

object seen = args switch
{
    ["contract", var contract, .. var folders] => await Handlers.PlayAsync(contract, folders),
    ["typed", var folder] => await Handlers.ReadTypesAsync(folder),
    ["unreported", var folder] => await Handlers.LoseReportAsync(folder),
    ["beside", var folder] => await Handlers.FailBesidePauseAsync(folder),
    ["messages", var tables] => await Handlers.SendAsync(tables),
    ["nested", var depth, .. var limits] => await Handlers.NestAsync(int.Parse(depth), limits is [var limit] ? new() { MaxDepth = int.Parse(limit) } : null),
    ["streams", var table] => await Databases.FollowAsync(table),
    ["readers", var table] => await Databases.ShareAsync(table),
    ["ended"] => await Databases.EndAsync(),
    ["replication", var table] => await Databases.ReplicateAsync(table),
    ["fixture", var folder] => await Leases.UseAsync(folder),
    ["fixtures", var folder] => await Leases.ShareAsync(folder),
    _ => throw new ArgumentException($"No operation `{string.Join(' ', args)}`"),
};
Console.WriteLine(JsonSerializer.Serialize(seen));
return 0;
