using System.Data.Common;
using Zirbana;

namespace Messaging;

// --- [OPERATIONS] ----------------------------------------------------------------------

public static class Dispatch
{
    extension<TMessage>(IJobSender<TMessage> queue)
    {
        public async Task<Guid> SendOnceAsync(DbTransaction transaction, string key, TMessage message, TimeSpan within, CancellationToken cancellationToken = default) =>
            Guid.Parse(await queue.SendAsync(transaction.Connection!, message, new() { Key = key, Deadline = within }, cancellationToken: cancellationToken));
    }
}
