// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
// Usage: loaded by Profile-App.ps1 -LiveDirectory X:\Session via Add-Type.
// Keep compatible with the .NET Framework compiler in Windows PowerShell 5.1.
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading;

public sealed class KosmLiveProfile : IDisposable
{
    // Match the evidence consumed by kosm-apps. Do not copy general debug text,
    // command lines, environment, desktop images or the entire UMD profile.
    static readonly string[] Prefixes = {
        "umd11 stats ", "umd11 counted ", "umd11 fallback ", "umd11 FAIL ",
        "umd12 fallback ResolveQueryData ", "umd12 timestamp queries: ", "umd12 occlusion queries: ",
        "umd12 frame ", "CreateResource fmt,samples,w,h ", "umd12 CreateCommandQueue type ",
        "umd12 CreateQueryHeap type ", "umd12 reserved resource ", "umd12 tile request range mask ",
        "umd12 UpdateTileMappings ", "umd12 tile remap disabled ", "umd12 CopyTileMappings ",
        "CheckFormatSupport format, answer ", "CheckMultisampleQualityLevels format, samples, levels ",
        "umd12 GetCaps ", "umd12 STUB first called: ", "first call of table slot ",
        "first call of DXGI table entry ", "umd12 FAIL ", "umd12 ResolveQueryData: query type ",
        "umd12 WriteBufferImmediate: inner list", "umd12 first ", "umd async: ends: ",
        "winemetal: KOSM_OPEN ", "first blt: ", "winemetal: FAILED: D3DKMT",
        "winemetal: FAILED: no adapter", "winemetal: FAILED: gdi32", "winemetal: FAILED: LoadLibrary gdi32",
        "winemetal: FAILED: kosm ctx ", "work lost in winemetal", "umd12 inner: device removed",
        "CreateDevice refused", "Map failed ", "NV12 readback Map failed ", "umd12 CreateHeapAndResource failed ",
        "umd12 cl Close failed ", "CreateDevice pid=", "OpenAdapter10_2 ", "CreateDevice interface ",
        "umd12 OpenAdapter12", "umd12 CreateDevice:", "umd12 CopyTextureRegion: buffer footprint to buffer footprint left out",
        "umd12 CopyTiles for textures left out", "umd12 ExecuteBundle: bundles are not carried out yet",
        "umd12 cl SetPredication ignored", "umd12 ResolveSubresourceRegion: part of a subresource",
        "umd12 stand-in "
    };
    static readonly Regex Shader = new Regex(@"^umd12 .+? (DXBC|DXIL|container) \w+_\d+_\d+ bytes \d+ hash 0x[\da-f]+ container \d+$");
    static readonly Regex Allocation = new Regex(@"^umd12 AllocationInfo type (\d+) .*? (format \d+ samples \d+)");
    static readonly Regex Resource = new Regex(@"^umd12 raw +res args: reuse hResource 0x[\da-f]+ offset 0x[\da-f]+ " +
        @"(type (\d+) width (0x[\da-f]+) height \d+ depth/array \d+ mips \d+ format \d+ samples \d+/\d+) " +
        @"layout \d+ flags 0x[\da-f]+ state 0x[\da-f]+ row major 0x[\da-f]+$");
    static readonly Regex ProfileName = new Regex(@"^umd-([1-9][0-9]{0,9})-0x[0-9a-fA-F]{1,16}\.log$");
    static readonly Regex Header = new Regex(@"^umd process v=1 pid=([1-9][0-9]*) umd=(arm64|arm64ec|x86) exe=[^\\/\x00-\x1f]+$");
    static readonly UTF8Encoding Utf8 = new UTF8Encoding(false, true);

    sealed class Source
    {
        public readonly byte[] Tail = new byte[16384];
        public int Used;
        public long Offset, Line;
        public readonly HashSet<string> Groups = new HashSet<string>();

        public string Select(string line)
        {
            // One example per group in kosm-apps, per driver load. Zeroes
            // outside the key are placeholders, not observed field values.
            if (line.StartsWith("umd12 AllocationInfo ", StringComparison.Ordinal)) {
                Match a = Allocation.Match(line);
                if (!a.Success || !Groups.Add(a.Groups[2].Value)) return null;
                return "umd12 AllocationInfo type " + a.Groups[1].Value + " ... " + a.Groups[2].Value;
            }
            if (line.StartsWith("umd12 raw ", StringComparison.Ordinal)) {
                Match r = Resource.Match(line);
                if (!r.Success) return null;
                string key = r.Groups[2].Value == "1" ? r.Groups[3].Value : r.Groups[1].Value;
                if (!Groups.Add(key)) return null;
                return "umd12 raw res args: reuse hResource 0x0 offset 0x0 " + r.Groups[1].Value +
                       " layout 0 flags 0x0 state 0x0 row major 0x0";
            }
            foreach (string prefix in Prefixes)
                if (line.StartsWith(prefix, StringComparison.Ordinal)) return line;
            return Shader.IsMatch(line) ? line : null;
        }
    }

    readonly Dictionary<string, Source> sources = new Dictionary<string, Source>();
    readonly byte[] buffer = new byte[256 * 1024];
    readonly MemoryStream packet = new MemoryStream();
    readonly string folder, share, pending;
    readonly long duration, budget, rawLimit;
    readonly Stopwatch clock = new Stopwatch();
    readonly long epoch;
    long published, lastFlush, lastTick;
    int serial;
    bool started, stagingClosed;
    GodotOutput godot;
    public long RawBytes { get; private set; }
    public string Reason { get; private set; }

    public KosmLiveProfile(string source, string destination, int seconds, long maxBytes, long maxRawBytes)
    {
        if (seconds < 1 || seconds > 3600 || maxBytes < 512 || maxRawBytes < 1)
            throw new ArgumentOutOfRangeException();
        folder = Path.GetFullPath(source);
        share = Path.GetFullPath(destination);
        if (!Directory.Exists(folder) || !Directory.Exists(share))
            throw new DirectoryNotFoundException("Both profile and exchange directories must exist.");
        foreach (string entry in Directory.EnumerateFileSystemEntries(share))
            throw new IOException("Use a new empty exchange directory for each live session.");
        pending = Path.Combine(share, "kosm-pending");
        Directory.CreateDirectory(pending);
        duration = seconds * 1000L;
        budget = maxBytes;
        rawLimit = maxRawBytes;
        epoch = (DateTime.UtcNow.Ticks - 621355968000000000L) / TimeSpan.TicksPerMillisecond;
        clock.Start();
    }

    // Keep draining even when the exchange is slow or closed. The only data
    // passed to the publisher are two numbers per complete, matching line.
    sealed class GodotOutput
    {
        static readonly Regex Fps = new Regex(@"\AProject FPS: ([0-9]{1,5}) \([0-9]{1,6}(?:\.[0-9]{1,6})? mspf\)\z");
        readonly Queue<string> samples = new Queue<string>();
        readonly Process game;
        readonly Stopwatch clock;
        readonly Stream pipe;
        volatile bool discard;
        public volatile string Error;

        public GodotOutput(Process process, Stopwatch timer)
        {
            game = process;
            clock = timer;
            pipe = game.StandardOutput.BaseStream;
            new Thread(Read) { IsBackground = true, Name = "Godot stdout" }.Start();
        }

        void Read()
        {
            byte[] chunk = new byte[4096], line = new byte[80];
            int used = 0;
            try {
                int count;
                while ((count = pipe.Read(chunk, 0, chunk.Length)) > 0) {
                    if (discard) continue;
                    for (int i = 0; i < count; ++i) {
                        if (chunk[i] != 10) {
                            if (used < line.Length) line[used++] = chunk[i];
                            continue;
                        }
                        int n = used;
                        used = 0;
                        if (n == 0 || n == line.Length || line[0] != 'P') continue;
                        if (line[n - 1] == 13) --n;
                        Match m = Fps.Match(Encoding.ASCII.GetString(line, 0, n));
                        if (!m.Success || discard || game.HasExited) continue;
                        long observed = clock.ElapsedMilliseconds;
                        lock (samples) {
                            if (samples.Count == 64) {
                                Error = "engine_limit";
                                discard = true;
                                break;
                            }
                            samples.Enqueue(observed + " " + int.Parse(m.Groups[1].Value, CultureInfo.InvariantCulture));
                        }
                    }
                }
            } catch (IOException) {
                if (!discard) Error = "engine_read_error";
            } catch (InvalidOperationException) {
                if (!discard) Error = "engine_read_error";
            }
        }

        public string[] Take()
        {
            lock (samples) {
                string[] batch = samples.ToArray();
                samples.Clear();
                return batch;
            }
        }

        public void Stop() { discard = true; }
    }

    string enginePrefix;

    public void StartGodot(Process game)
    {
        if (started) throw new InvalidOperationException();
        int pid = game.Id;
        enginePrefix = "\t-\t0\tengine godot_fps " + pid + " ";
        godot = new GodotOutput(game, clock);
        Start(pid);
    }

    public void Start(int pid)
    {
        if (started || pid < 1) throw new InvalidOperationException();
        started = true;
        Write("0\t-\t0\tstart " + epoch + " " + pid);
        if (godot != null) Write("0" + enginePrefix + "started");
        Publish();
    }

    void Commit(string temp, string destination)
    {
        using (var file = new FileStream(temp, FileMode.CreateNew, FileAccess.Write, FileShare.None))
            packet.WriteTo(file);
        File.Move(temp, destination);
    }

    void Publish()
    {
        if (packet.Length == 0) return;
        // A mapped WebDAV drive may expose changes only on close. Publish
        // immutable batches by rename, never overwrite a previous packet.
        string id = (serial + 1).ToString("D6", CultureInfo.InvariantCulture);
        string path = Path.Combine(share, id);
        if (Reason != null || stagingClosed) {
            Commit(path + ".tmp", path + ".tsv");
        } else {
            try {
                Commit(Path.Combine(pending, id + ".tmp"), path + ".tsv");
            } catch (IOException) {
                // WebClient caches a negative File.Exists("STOP"). The Mac
                // also closes the staging directory. Flush only the pending
                // records via the root, then end. The Mac checks for STOP
                // independently before treating this as an intentional stop.
                stagingClosed = true;
                Commit(path + ".tmp", path + ".tsv");
            }
        }
        ++serial;
        published += packet.Length;
        packet.SetLength(0);
        lastFlush = clock.ElapsedMilliseconds;
    }

    void Write(string record)
    {
        byte[] bytes = Utf8.GetBytes(record + "\n");
        if (packet.Length + bytes.Length > buffer.Length) Publish();
        packet.Write(bytes, 0, bytes.Length);
    }

    bool Emit(string record)
    {
        // Reserve room for the final control record, even on budget exhaustion.
        int size = Utf8.GetByteCount(record);
        if (size > 16384) return Finish("line_limit");
        if (published + packet.Length + size + 1 + 128 > budget)
            return Finish("byte_limit");
        Write(record);
        if (stagingClosed) return Finish("staging_closed");
        return true;
    }

    bool Consume(string name, string pid, Source state, int count)
    {
        long ms = clock.ElapsedMilliseconds;
        for (int i = 0; i < count; ++i) {
            ++RawBytes;
            ++state.Offset;
            if (buffer[i] != 10) {
                if (state.Used == state.Tail.Length) return Finish("line_limit");
                state.Tail[state.Used++] = buffer[i];
                continue;
            }
            ++state.Line;
            int n = state.Used;
            state.Used = 0;
            if (n > 0 && state.Tail[n - 1] == 13) --n;
            string line;
            try { line = Utf8.GetString(state.Tail, 0, n); }
            catch (DecoderFallbackException) { return Finish("bad_record"); }
            if (state.Line == 1) {
                if (Header.Match(line).Groups[1].Value != pid) return Finish("bad_header");
            } else {
                if (line.StartsWith("umd process ", StringComparison.Ordinal)) return Finish("mixed_profile");
                line = state.Select(line);
                if (line == null) continue;
            }
            if (line.IndexOfAny(new char[] { '\t', '\r', '\0' }) >= 0) return Finish("bad_record");
            if (!Emit(ms + "\t" + name + "\t" + state.Line + "\t" + line)) return false;
        }
        return true;
    }

    public bool Gpu(int pid, int peak)
    {
        if (peak < -1 || peak > 100 || !started || pid < 1) throw new ArgumentOutOfRangeException();
        return Reason == null && Emit(clock.ElapsedMilliseconds + "\t-\t0\tgpu " + pid + " " + peak);
    }

    long lastCost, cpuTicks;

    // Sample only the launched process. Access to performance counters may
    // disappear before the child profiles stop arriving.
    public bool Poll(Process game)
    {
        long now = clock.ElapsedMilliseconds;
        if (Reason != null || now - lastCost < 1000) return Poll();
        long ticks, bytes;
        try {
            game.Refresh();
            if (game.HasExited) return Poll();
            ticks = game.TotalProcessorTime.Ticks;
            bytes = game.WorkingSet64;
        } catch (InvalidOperationException) { return Poll(); }
          catch (System.ComponentModel.Win32Exception) { return Poll(); }
        long elapsed = now - lastCost;
        if (lastCost > 0 && ticks >= cpuTicks) {
            double fraction = (ticks - cpuTicks) / (double)TimeSpan.TicksPerMillisecond
                            / elapsed / Environment.ProcessorCount;
            int permille = (int)Math.Min(1000, Math.Round(1000 * fraction));
            if (!Emit(now + "\t-\t0\tcost " + game.Id + " " + permille + " " + bytes)) return false;
        }
        lastCost = now;
        cpuTicks = ticks;
        return Poll();
    }

    public bool Poll() { return ReadProfiles(false); }

    // Only after the writer exits. A final regular Poll may end at a block
    // boundary inside a record. Preserve the raw cap and partial-line check.
    public void EndAfterExit()
    {
        if (ReadProfiles(true)) End("stop");
    }

    bool ReadProfiles(bool drain)
    {
        if (!started) throw new InvalidOperationException();
        if (Reason != null) return false;
        if (clock.ElapsedMilliseconds >= duration) return Finish("time_limit");
        if (File.Exists(Path.Combine(folder, "STOP")) || File.Exists(Path.Combine(share, "STOP")))
            return Finish("stop");
        if (godot != null) {
            if (godot.Error != null) return Finish(godot.Error);
            foreach (string sample in godot.Take())
                if (!Emit(clock.ElapsedMilliseconds + enginePrefix + sample)) return false;
        }
        foreach (string path in Directory.EnumerateFiles(folder, "umd-*.log")) {
            string name = Path.GetFileName(path);
            Match match = ProfileName.Match(name);
            if (!match.Success || (File.GetAttributes(path) & FileAttributes.ReparsePoint) != 0) continue;
            Source state;
            if (!sources.TryGetValue(name, out state)) {
                if (sources.Count >= 32) return Finish("source_limit");
                sources.Add(name, state = new Source());
            }
            using (var file = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite)) {
                if (file.Length < state.Offset) return Finish("truncated");
                file.Position = state.Offset;
                // Give other processes a turn, even under continuous logging.
                for (int block = 0; drain || block < 4; ++block) {
                    if (clock.ElapsedMilliseconds >= duration) return Finish("time_limit");
                    int n = file.Read(buffer, 0, (int)Math.Min(buffer.Length, rawLimit - RawBytes));
                    if (n == 0) break;
                    if (!Consume(name, match.Groups[1].Value, state, n)) return false;
                    if (RawBytes >= rawLimit) return Finish("raw_limit");
                }
            }
        }
        long now = clock.ElapsedMilliseconds;
        if (now - lastTick >= 1000) {
            lastTick = now;
            if (!Emit(now + "\t-\t0\ttick")) return false;
        }
        if (now - lastFlush >= 500) Publish();
        if (stagingClosed) return Finish("staging_closed");
        return true;
    }

    public void End(string reason)
    {
        if (!Regex.IsMatch(reason, @"^[a-z_]{1,32}$")) throw new ArgumentException("reason");
        Finish(reason);
    }

    bool Finish(string reason)
    {
        if (Reason != null || !started) return false;
        if (godot != null) godot.Stop();
        Reason = reason;
        int partial = 0;
        foreach (Source state in sources.Values) if (state.Used != 0) ++partial;
        Write(clock.ElapsedMilliseconds + "\t-\t0\tend " + reason + " " + RawBytes + " " + partial);
        Publish();
        return false;
    }

    public void Dispose()
    {
        try { End("interrupted"); }
        finally { packet.Dispose(); }
    }
}
