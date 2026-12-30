using System.Buffers.Binary;
using System.Collections.Concurrent;
using System.Net;
using System.Net.Sockets;
using System.Text;

// --- [TYPES] ---------------------------------------------------------------------------

internal sealed record Refusal(string State);

internal sealed record Done;

internal sealed record Announced(string Text, string Channel);

internal union Reply(string, bool, Announced, Refusal, Done);

internal sealed class PostgresServer : IAsyncDisposable
{
    private static readonly (uint Oid, string Name, char Kind)[] Types =
        [(16, "bool", 'b'), (17, "bytea", 'b'), (20, "int8", 'b'), (21, "int2", 'b'), (23, "int4", 'b'), (25, "text", 'b'), (114, "json", 'b'), (701, "float8", 'b'), (705, "unknown", 'p'), (1043, "varchar", 'b'), (1184, "timestamptz", 'b'), (1186, "interval", 'b')];

    private readonly TcpListener _listener = new(IPAddress.Loopback, 0);

    private readonly ConcurrentDictionary<Session, string> _sessions = new();

    private readonly Func<string, string?[], Reply> _answer;

    private int _connections;

    public PostgresServer(Func<string, string?[], Reply> answer)
    {
        _answer = answer;
        _listener.Start();
        Port = ((IPEndPoint)_listener.LocalEndpoint).Port;
        _ = AcceptAsync();
    }

    public int Port { get; }

    public int Connections => _connections;

    public bool IsHeard => !_sessions.IsEmpty;

    public Task NotifyAsync(string channel) => Task.WhenAll(_sessions.Where(session => session.Value == channel).Select(session => session.Key.SendAsync('A', [.. Number(1), .. Text(channel), .. Text("")])));

    public ValueTask DisposeAsync()
    {
        _listener.Stop();
        return ValueTask.CompletedTask;
    }

    private async Task AcceptAsync()
    {
        try
        {
            while (true)
            {
                Session session = new(await _listener.AcceptTcpClientAsync(), this);
                Interlocked.Increment(ref _connections);
                _ = session.ServeAsync();
            }
        }
        catch (Exception closed) when (closed is ObjectDisposedException or SocketException)
        {
        }
    }

    private static byte[] Text(string text) => [.. Encoding.UTF8.GetBytes(text), 0];

    private static byte[] Number(int number)
    {
        byte[] bytes = new byte[sizeof(int)];
        BinaryPrimitives.WriteInt32BigEndian(bytes, number);
        return bytes;
    }

    private static byte[] Short(int number) => Number(number)[2..];

    // --- [SESSIONS]

    private sealed class Session(TcpClient client, PostgresServer server)
    {
        private const int StartupLength = 8;

        private readonly NetworkStream _stream = client.GetStream();

        private readonly SemaphoreSlim _writing = new(1);

        private char _transaction = 'I';

        public async Task ServeAsync()
        {
            try
            {
                using (client) await ConverseAsync();
            }
            catch (IOException)
            {
            }
            finally
            {
                server._sessions.TryRemove(this, out _);
            }
        }

        public async Task SendAsync(char kind, byte[] body)
        {
            await _writing.WaitAsync();
            try
            {
                await _stream.WriteAsync((byte[])[(byte)kind, .. Number(body.Length + sizeof(int)), .. body]);
            }
            finally
            {
                _writing.Release();
            }
        }

        private async Task ConverseAsync()
        {
            while (await StartAsync() is false) await _stream.WriteAsync("N"u8.ToArray());
            await SendAsync('R', Number(0));
            await SendAsync('S', [.. Text("server_version"), .. Text("19.0")]);
            await SendAsync('S', [.. Text("integer_datetimes"), .. Text("on")]);
            await SendAsync('K', [.. Number(1), .. Number(1)]);
            await SendAsync('Z', [(byte)_transaction]);
            (string sql, uint[] types, string?[] parameters, Reply reply, bool isSkipping) = ("", [], [], new Done(), false);
            while (true)
            {
                (char kind, byte[] body) = await ReadAsync();
                switch (kind)
                {
                    case 'X':
                        return;
                    case 'S':
                        isSkipping = false;
                        await SendAsync('Z', [(byte)_transaction]);
                        break;
                    case 'Q':
                        await QueryAsync(Encoding.UTF8.GetString(body, 0, body.Length - 1));
                        await SendAsync('Z', [(byte)_transaction]);
                        break;
                    case 'P' when !isSkipping:
                        (sql, types) = Parse(body);
                        await SendAsync('1', []);
                        break;
                    case 'B' when !isSkipping:
                        parameters = Bind(body, types);
                        await SendAsync('2', []);
                        break;
                    case 'D' when !isSkipping:
                        reply = server._answer(sql, parameters);
                        isSkipping = reply is Refusal;
                        await (reply switch
                        {
                            Refusal(var state) => SendAsync('E', [(byte)'S', .. Text("ERROR"), (byte)'V', .. Text("ERROR"), (byte)'C', .. Text(state), (byte)'M', .. Text("refused"), 0]),
                            bool => DescribeAsync(16, 1, "value"),
                            string or Announced => DescribeAsync(25, 1, "value"),
                            Done or null => SendAsync('n', []),
                        });
                        break;
                    case 'E' when !isSkipping:
                        await ExecuteAsync(sql, reply);
                        break;
                }
            }
        }

        // --- [MESSAGES]

        private async Task<bool> StartAsync()
        {
            byte[] head = new byte[StartupLength];
            await _stream.ReadExactlyAsync(head);
            int length = BinaryPrimitives.ReadInt32BigEndian(head);
            await _stream.ReadExactlyAsync(new byte[length - StartupLength]);
            return BinaryPrimitives.ReadInt32BigEndian(head.AsSpan(sizeof(int))) >> 16 is 3;
        }

        private async Task<(char Kind, byte[] Body)> ReadAsync()
        {
            byte[] head = new byte[1 + sizeof(int)];
            await _stream.ReadExactlyAsync(head);
            byte[] body = new byte[BinaryPrimitives.ReadInt32BigEndian(head.AsSpan(1)) - sizeof(int)];
            await _stream.ReadExactlyAsync(body);
            return ((char)head[0], body);
        }

        private static (string Sql, uint[] Types) Parse(byte[] body)
        {
            int name = Array.IndexOf(body, (byte)0) + 1;
            int sql = Array.IndexOf(body, (byte)0, name) + 1;
            int count = BinaryPrimitives.ReadInt16BigEndian(body.AsSpan(sql));
            return (Encoding.UTF8.GetString(body, name, sql - name - 1), [.. Enumerable.Range(0, count).Select(index => BinaryPrimitives.ReadUInt32BigEndian(body.AsSpan(sql + 2 + index * 4)))]);
        }

        private static string?[] Bind(byte[] body, uint[] types)
        {
            int portal = Array.IndexOf(body, (byte)0) + 1;
            int next = Array.IndexOf(body, (byte)0, portal) + 1;
            next += 2 + 2 * BinaryPrimitives.ReadInt16BigEndian(body.AsSpan(next));
            string?[] parameters = new string?[BinaryPrimitives.ReadInt16BigEndian(body.AsSpan(next))];
            next += 2;
            for (int index = 0; index < parameters.Length; index++)
            {
                int length = BinaryPrimitives.ReadInt32BigEndian(body.AsSpan(next));
                next += sizeof(int);
                if (length < 0) continue;
                ReadOnlySpan<byte> value = body.AsSpan(next, length);
                parameters[index] = types[index] switch
                {
                    16 => value[0] is 1 ? "true" : "false",
                    20 => $"{BinaryPrimitives.ReadInt64BigEndian(value)}",
                    _ => Encoding.UTF8.GetString(value),
                };
                next += length;
            }

            return parameters;
        }

        private Task DescribeAsync(int type, int format, params string[] columns) =>
            SendAsync('T', [.. Short(columns.Length), .. columns.SelectMany(column => (byte[])[.. Text(column), .. Number(0), .. Short(0), .. Number(type), .. Short(-1), .. Number(-1), .. Short(format)])]);

        private Task SendRowAsync(IReadOnlyList<byte[]?> cells) =>
            SendAsync('D', [.. Short(cells.Count), .. cells.SelectMany(static cell => cell is null ? Number(-1) : (byte[])[.. Number(cell.Length), .. cell])]);

        // --- [STATEMENTS]

        private async Task ExecuteAsync(string sql, Reply reply)
        {
            string word = sql.Split(' ')[0];
            if (word is "BEGIN") _transaction = 'T';
            if (word is "LISTEN") server._sessions[this] = sql.Split('"')[1];
            if (reply is bool flag) await SendRowAsync([BitConverter.GetBytes(flag)]);
            if (reply is string text) await SendRowAsync([Encoding.UTF8.GetBytes(text)]);
            if (reply is Announced { Text: var missed }) await SendRowAsync([Encoding.UTF8.GetBytes(missed)]);
            await SendAsync('C', Text(reply is Done ? word : $"{word} 1"));
            if (reply is Announced { Channel: var channel }) await server.NotifyAsync(channel);
        }

        private async Task QueryAsync(string sql)
        {
            if (!sql.Contains("SELECT version()", StringComparison.Ordinal))
            {
                _transaction = 'I';
                await SendAsync('C', Text(sql.Split(' ')[0]));
                return;
            }

            await DescribeAsync(25, 0, "version");
            await SendRowAsync([Encoding.UTF8.GetBytes("PostgreSQL 19.0")]);
            await SendAsync('C', Text("SELECT 1"));
            await DescribeAsync(25, 0, "nspname", "oid", "typname", "typtype", "typnotnull", "elemtypoid");
            foreach ((uint oid, string name, char kind) in Types) await SendRowAsync([.. ((string[])["pg_catalog", $"{oid}", name, $"{kind}", "f"]).Select(static text => Encoding.UTF8.GetBytes(text)), null]);
            await SendAsync('C', Text($"SELECT {Types.Length}"));
            await DescribeAsync(25, 0, "oid", "attname", "atttypid");
            await SendAsync('C', Text("SELECT 0"));
            await DescribeAsync(25, 0, "oid", "enumlabel");
            await SendAsync('C', Text("SELECT 0"));
        }
    }
}
