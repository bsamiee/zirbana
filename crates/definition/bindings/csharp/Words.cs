    internal sealed class Converter : JsonConverter<Words>
    {
        public override Words Read(ref Utf8JsonReader reader, System.Type type, JsonSerializerOptions options) => Parse(reader.GetString()!);

        public override void Write(Utf8JsonWriter writer, Words value, JsonSerializerOptions options) => writer.WriteStringValue(value.Word);

        public override Words ReadAsPropertyName(ref Utf8JsonReader reader, System.Type type, JsonSerializerOptions options) => Parse(reader.GetString()!);

        public override void WriteAsPropertyName(Utf8JsonWriter writer, Words value, JsonSerializerOptions options) => writer.WritePropertyName(value.Word);
    }
