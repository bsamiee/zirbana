namespace Zirbana;

using System;
using Grpc.Net.Client;

// --- [OPERATIONS] ----------------------------------------------------------------------

public static class ProcessChannels
{
    extension(IProcessConnection connection)
    {
        /// <summary>Channel to the gRPC services of this process. Their clients take it, and disposing it closes its connections.</summary>
        public GrpcChannel CreateChannel(Action<GrpcChannelOptions>? configure = null)
        {
            GrpcChannelOptions options = new() { DisposeHttpClient = true, HttpHandler = connection.CreateHandler() };
            configure?.Invoke(options);
            return GrpcChannel.ForAddress(connection.Url, options);
        }
    }
}
