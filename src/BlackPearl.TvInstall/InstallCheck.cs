using BlackPearl.Core;
using System.Text.Json;

// Exercise the packaged, trimmed helper and Windows vault without touching a
// real TV profile, fetching an offer, or connecting to any device.
internal static class InstallCheck
{
    internal static async Task Run(ITvKeyProtection protection)
    {
        var temp = Directory.CreateTempSubdirectory("BlackPearl-TV-check-");
        try
        {
            const string id = "0123456789abcdef0123456789abcdef";
            var old = Path.Combine(temp.FullName, id + ".json");
            File.WriteAllText(old, "invalid old settings");
            var profiles = new TvProfiles(temp.FullName, protection);
            var settings = new TvLocalSettings("192.168.1.2", "TEST-TV", "test", false);
            profiles.SaveSettings(id, settings, CancellationToken.None);
            using var input = new StringReader($$"""
                {"allow":false}
                {"allow":true}
                {"op":"info","hostVersion":"1.0.0","id":"{{id}}"}
                {"op":"update","hostVersion":"1.0.0","id":"{{id}}","address":"192.168.1.2","current":"1.0.0","manual":false}
                {"op":"automatic","hostVersion":"1.0.0","id":"{{id}}","enabled":true}
                {"op":"info","hostVersion":"1.0.0","id":"../invalid"}
                {"op":"remove","hostVersion":"1.0.0","id":"{{id}}"}
                {"op":"info","hostVersion":"1.0.0","id":"{{id}}"}
                {"op":"update","hostVersion":"1.0.0","id":"{{id}}","address":"192.168.1.2","current":"1.0.0","manual":true}
                """);
            using var output = new StringWriter();
            var helper = new LocalTv(temp.FullName, protection, input, output);
            if (await helper.Confirm("install", "1.0.1", false) || !await helper.Confirm("save"))
                throw new InvalidDataException("TV helper confirmation failed.");
            await helper.Run();
            using var lines = new StringReader(output.ToString());
            // Check the actual wire names independently of the response serializer.
            void Expect(string expected)
            {
                if (!JsonElement.DeepEquals(JsonElement.Parse(lines.ReadLine()!), JsonElement.Parse(expected)))
                    throw new InvalidDataException("Unexpected TV helper response.");
            }
            Expect("""{"confirm":"install","version":"1.0.1","automatic":false}""");
            Expect("""{"confirm":"save"}""");
            Expect("""{"ok":true,"local":true,"automatic":false}""");
            Expect("""{"ok":true,"automatic":false,"status":"TV confirmed 1.0.0."}""");
            Expect("""{"ok":true,"automatic":true}""");
            var invalid = JsonElement.Parse(lines.ReadLine()!);
            if (invalid.GetProperty("ok").GetBoolean() || string.IsNullOrEmpty(invalid.GetProperty("error").GetString()))
                throw new InvalidDataException("TV helper accepted an invalid pairing ID.");
            Expect("""{"ok":true}""");
            Expect("""{"ok":true,"local":false,"automatic":false}""");
            Expect("""{"ok":false,"error":"Set up local signing for this TV first."}""");
            if (lines.ReadLine() != null || profiles.LocalSettings(id) != null || File.ReadAllText(old) != "invalid old settings")
                throw new InvalidDataException("TV helper self-check failed.");
        }
        finally { temp.Delete(true); }
    }
}
