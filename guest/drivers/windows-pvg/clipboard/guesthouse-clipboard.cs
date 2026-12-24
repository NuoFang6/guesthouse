// SPDX-License-Identifier: GPL-2.0-or-later
// Guesthouse: this Windows machine's clipboard, shared with the Mac while the machine's window is open.
//
// The Mac app gives the machine a serial port of virtio's named com.ruxn.guesthouse.clipboard, which
// virtio-win's serial driver (vioser) makes \\.\Global\<name>; this is its end in the guest, one in
// each signed-in person's session, as the clipboard is the session's. Each way a line is one JSON
// object. Old peers exchange text as before. After both advertise v2, bounded binary bodies
// follow their JSON headers. See shared/clipboard/src/wire.rs and transfer.cs.
//
// Changes are heard with AddClipboardFormatListener, never looked for. Without the port (a machine
// started by an app from before it, or no serial driver) it waits quietly and tries again.
//
// Built by guesthouse-clipboard-install.ps1 with the compiler that comes with Windows, so C# 5 only,
// and nothing but the .NET Framework.
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Web.Script.Serialization;
using System.Windows.Forms;
using Microsoft.Win32.SafeHandles;

namespace Guesthouse
{

// What may cross, and how its lines end, in one place.
static class ClipboardText
{
    public const int MostTextBytes = 1 << 20;
    // JSON writes some characters as six.
    public const int MostLineBytes = 6 * MostTextBytes + 64;
    static readonly UTF8Encoding StrictUtf8 = new UTF8Encoding(false, true);

    // Some text, not too much of it, and no NUL, which the Mac's end refuses.
    public static bool Passes(string text)
    {
        if (string.IsNullOrEmpty(text) || text.IndexOf('\0') >= 0) return false;
        try { return StrictUtf8.GetByteCount(text) <= MostTextBytes; }
        catch (EncoderFallbackException) { return false; } // half of a surrogate pair is not text
    }

    // The Mac's clipboard and the port end lines with LF, Windows' clipboard with CRLF.
    public static string ForMac(string windowsText) { return windowsText.Replace("\r\n", "\n"); }

    public static string ForWindows(string macText) { return ForMac(macText).Replace("\n", "\r\n"); }
}

// The lines that go over the port.
static class Protocol
{
    const string Kinds = "\"kinds\":[\"text\",\"image/png\",\"text/rtf+plain\",\"files\",\"drop\",\"drag\",\"mac-offer\",\"drop-target\"]}\n";
    public static readonly byte[] Start = Encoding.ASCII.GetBytes("{\"hello\":2,\"start\":true," + Kinds);
    public static readonly byte[] Hello = Encoding.ASCII.GetBytes("{\"hello\":2," + Kinds);
    static readonly UTF8Encoding StrictUtf8 = new UTF8Encoding(false, true);

    public static byte[] TextLine(string text)
    {
        var message = new Dictionary<string, object> { { "text", text } };
        return Encoding.UTF8.GetBytes(Json().Serialize(message) + "\n");
    }

    public static byte[] Line(object value)
    {
        return Encoding.UTF8.GetBytes(Json().Serialize(value) + "\n");
    }

    public static IDictionary<string, object> Parse(byte[] line)
    {
        try { return Json().DeserializeObject(StrictUtf8.GetString(line)) as IDictionary<string, object>; }
        catch (ArgumentException) { return null; }
        catch (InvalidOperationException) { return null; }
    }

    public static bool TryGetDict(IDictionary<string, object> map, string key, out IDictionary<string, object> value)
    {
        object raw;
        value = map != null && map.TryGetValue(key, out raw) ? raw as IDictionary<string, object> : null;
        return value != null;
    }

    public static bool TryGetString(IDictionary<string, object> map, string key, out string value)
    {
        object raw;
        value = map != null && map.TryGetValue(key, out raw) ? raw as string : null;
        return value != null;
    }

    public static bool TryGetArray(IDictionary<string, object> map, string key, out object[] value)
    {
        object raw;
        value = map != null && map.TryGetValue(key, out raw) ? raw as object[] : null;
        return value != null;
    }

    public static bool TryGetBool(IDictionary<string, object> map, string key, out bool value)
    {
        value = false;
        object raw;
        if (map == null || !map.TryGetValue(key, out raw) || !(raw is bool)) return false;
        value = (bool)raw;
        return true;
    }

    public static bool TryGetInt64(IDictionary<string, object> map, string key, out long value)
    {
        value = 0;
        object raw;
        if (map == null || !map.TryGetValue(key, out raw) || raw == null) return false;
        if (raw is int) { value = (int)raw; return true; }
        if (raw is long) { value = (long)raw; return true; }
        if (raw is decimal)
        {
            decimal d = (decimal)raw;
            if (d == Math.Truncate(d) && d >= long.MinValue && d <= long.MaxValue) { value = (long)d; return true; }
        }
        return false;
    }

    public static bool TryGetInt32(IDictionary<string, object> map, string key, out int value)
    {
        value = 0;
        long wide;
        if (!TryGetInt64(map, key, out wide) || wide < int.MinValue || wide > int.MaxValue) return false;
        value = (int)wide;
        return true;
    }

    static JavaScriptSerializer Json()
    {
        return new JavaScriptSerializer { MaxJsonLength = ClipboardText.MostLineBytes };
    }
}

// One read can end in a header or body, or contain the end of one item and the next.
sealed class Frames
{
    const int BodyIdleMs = 5000;
    const int BodyWholeMs = 30000;
    readonly MemoryStream line = new MemoryStream();
    Item item;
    int offset;
    string checksum;
    readonly Stopwatch age = new Stopwatch();
    readonly Stopwatch idle = new Stopwatch();

    public bool Pending { get { return item != null || line.Length > 0; } }

    public void CheckTime()
    {
        if (item != null && age.ElapsedMilliseconds > BodyWholeMs) throw new IOException("Incomplete body");
        if (Pending && idle.ElapsedMilliseconds > BodyIdleMs) throw new IOException("Incomplete frame");
    }

    public void Add(byte[] bytes, int count, Action<IDictionary<string, object>> message,
        Func<long, ExplorerTarget> takeDropTarget, Action<Item, bool> put)
    {
        int at = 0;
        while (at < count)
        {
            if (item != null)
            {
                int n = Math.Min(item.Body.Length - offset, count - at);
                Buffer.BlockCopy(bytes, at, item.Body, offset, n);
                at += n;
                offset += n;
                if (offset == item.Body.Length)
                {
                    put(item, Item.Hash(item.Body) == checksum);
                    item = null;
                }
                continue;
            }
            int end = Array.IndexOf(bytes, (byte)10, at, count - at);
            int length = (end < 0 ? count : end) - at;
            if (line.Length + length > ClipboardText.MostLineBytes) throw new IOException("Long header");
            line.Write(bytes, at, length);
            if (end < 0) break;
            at = end + 1;
            var header = Protocol.Parse(line.ToArray());
            line.SetLength(0);
            if (header == null) continue;
            if (!header.ContainsKey("data")) { message(header); continue; }
            IDictionary<string, object> data;
            int size;
            long id;
            string kind, sum;
            if (!Protocol.TryGetDict(header, "data", out data) ||
                !Protocol.TryGetInt32(data, "bytes", out size) || size <= 0 || size > Item.Limit ||
                !Protocol.TryGetString(data, "kind", out kind) || kind.Length == 0 ||
                !Protocol.TryGetInt64(data, "id", out id) || id < 0 ||
                !Protocol.TryGetString(data, "sha256", out sum) || sum.Length == 0)
                throw new IOException("Invalid data header");
            item = new Item { Kind = kind, Id = id, Body = new byte[size] };
            if (item.Kind == Item.Drop)
                item.Target = takeDropTarget != null ? takeDropTarget(id) : ExplorerTarget.Capture();
            checksum = sum;
            offset = 0;
            age.Restart();
        }
        if (count > 0 && Pending) idle.Restart();
    }
}

// The port to the Mac, on a thread of its own. Text from the Mac goes to `fromMac`, on this thread.
sealed class MacPort
{
    const string PortPath = @"\\.\Global\com.ruxn.guesthouse.clipboard";
    const string KosmPortPath = @"\\.\KosmClipboard";
    // How long to wait for a port that is not there, as the Linux helper does.
    const int OpenRetryMs = 30000;
    // How often to try the hello while nobody is at the Mac's end.
    const int HelloRetryMs = 250;
    // vioser does not end a pending read when the Mac's end goes away, so a read that has waited
    // this long is called off and made again: also probes the write side so a fast reconnect is noticed.
    const int ProbeMs = 500;
    const int ReadBufferBytes = 64 * 1024;
    // A long text goes in pieces small enough for the driver's queue to the host.
    const int WritePieceBytes = 32 * 1024;
    const int WriteRetryMs = 100;
    // How long a full queue is waited on, as the Linux helper waits, before the Mac counts as gone.
    const int WritePatienceMs = 10000;
    // What vioser's and kosmstream's refusals come to: a write while nobody is at the Mac's end or
    // the queue is full (STATUS_CANT_WAIT), kosmstream's STATUS_PIPE_BROKEN (109, legacy) or
    // STATUS_PIPE_DISCONNECTED (233) while no host viewer is connected.
    const int ErrorCantWait = 554;
    const int ErrorBrokenPipe = 109;
    const int ErrorPipeNotConnected = 233;

    readonly Func<Item, bool> fromMac;
    readonly AutoResetEvent wake = new AutoResetEvent(false);
    readonly object gate = new object();
    Item waiting, offered;
    long nextId, withdrawn;
    bool talking;
    readonly HashSet<string> kinds = new HashSet<string>();

    // The port thread must be able to finish a delayed read without calling the
    // window thread, which is inside WM_RENDERFORMAT with the clipboard open.
    readonly Action<long, object[]> announce;
    readonly Action<ExplorerTarget> settleDrop;
    long pendingDropId;
    ExplorerTarget pendingDropTarget;
    long requestId;
    string requestKind;
    Item response;
    byte[] wantLine, receipt;

    public MacPort(Func<Item, bool> fromMac, Action<long, object[]> announce, Action<ExplorerTarget> settleDrop)
    {
        this.fromMac = fromMac;
        this.announce = announce;
        this.settleDrop = settleDrop;
    }

    public Item Request(long id, string kind)
    {
        lock (gate)
        {
            if (!talking || !kinds.Contains("mac-offer") || requestId != 0) return null;
            requestId = id;
            requestKind = kind;
            response = null;
            wantLine = Protocol.Line(new { want = new { id, kind } });
            wake.Set();
            Monitor.Wait(gate, kind == Item.Files ? 25000 : 8000);
            Item result = response;
            requestId = 0;
            response = null;
            wantLine = null;
            return result;
        }
    }

    void FinishRequest(Item item)
    {
        lock (gate)
        {
            if (requestId == 0) return;
            if (item != null && (item.Id != requestId || (item.Kind ?? "text") != requestKind)) return;
            response = item;
            Monitor.PulseAll(gate);
        }
    }

    public void Rendered(long id, bool ok)
    {
        lock (gate)
        {
            receipt = ok ? Protocol.Line(new { took = id }) :
                Protocol.Line(new { refuse = new { id, why = "Could not render clipboard item" } });
        }
        wake.Set();
    }
    public bool Supports(string kind) { lock (gate) return talking && kinds.Contains(kind); }

    public void Copied(Item item)
    {
        lock (gate)
        {
            if (!talking || item == null) return;
            if (item.Kind != null && !kinds.Contains(item.Kind)) item = new Item { Text = item.Text };
            if (item.Kind == null && !ClipboardText.Passes(item.Text)) return;
            Item last = waiting ?? offered;
            if (last != null && item.Kind != null && item.Kind != Item.Drag &&
                item.Kind == last.Kind && item.Body.Length == last.Body.Length &&
                Item.Hash(item.Body) == Item.Hash(last.Body)) return;
            item.Id = ++nextId;
            waiting = item;
            offered = null;
        }
        wake.Set();
    }

    public void CancelDrag()
    {
        lock (gate)
        {
            if (waiting != null && waiting.Kind == Item.Drag) waiting = null;
            if (offered == null || offered.Kind != Item.Drag) return;
            withdrawn = offered.Id;
            offered = null;
        }
        wake.Set();
    }

    public void Run()
    {
        while (true)
        {
            SafeFileHandle handle = Native.CreateFile(PortPath, Native.GenericRead | Native.GenericWrite, 0,
                IntPtr.Zero, Native.OpenExisting, Native.FileFlagOverlapped, IntPtr.Zero);
            if (handle.IsInvalid)
            {
                handle.Dispose();
                handle = Native.CreateFile(KosmPortPath, Native.GenericRead | Native.GenericWrite, 0,
                    IntPtr.Zero, Native.OpenExisting, Native.FileFlagOverlapped, IntPtr.Zero);
            }
            if (handle.IsInvalid)
            {
                handle.Dispose();
                Thread.Sleep(OpenRetryMs);
                continue;
            }
            try
            {
                using (var port = new OverlappedPort(handle, ReadBufferBytes)) Serve(port);
            }
            catch (Exception)
            {
                // The port went (the driver was updated, the device removed): open it anew.
            }
            Thread.Sleep(HelloRetryMs);
        }
    }

    void Serve(OverlappedPort port)
    {
        while (true)
        {
            WaitForMac(port);
            try { Converse(port); }
            catch (IOException) { } // the Mac's end went: say hello again once it is back
            catch (OperationCanceledException) { }
            finally
            {
                lock (gate)
                {
                    talking = false;
                    waiting = offered = null;
                    withdrawn = 0;
                    kinds.Clear();
                    receipt = wantLine = null;
                    FinishRequest(null);
                }
                pendingDropId = 0;
                pendingDropTarget = null;
            }
            Thread.Sleep(HelloRetryMs);
        }
    }

    // Says hello until the Mac's end takes it. What is on the clipboard here stays here: the Mac
    // answers with its own, the newer.
    void WaitForMac(OverlappedPort port)
    {
        while (true)
        {
            try
            {
                port.WriteAll(Protocol.Start, 0, Protocol.Start.Length);
                lock (gate) { talking = true; waiting = offered = null; withdrawn = 0; kinds.Clear(); }
                return;
            }
            catch (IOException e)
            {
                int err = Win32Error(e);
                if (err != ErrorCantWait && err != ErrorBrokenPipe && err != ErrorPipeNotConnected) throw;
            }
            Thread.Sleep(HelloRetryMs);
        }
    }

    ExplorerTarget TakeDropTarget(long id)
    {
        ExplorerTarget target = pendingDropTarget;
        long pendingId = pendingDropId;
        pendingDropTarget = null;
        pendingDropId = 0;
        if (target != null && pendingId == id) return target;
        return ExplorerTarget.Capture();
    }

    void Converse(OverlappedPort port)
    {
        pendingDropId = 0;
        pendingDropTarget = null;
        var lines = new Frames();
        var buffer = new byte[ReadBufferBytes];
        try
        {
            while (true)
            {
                lines.CheckTime();
                if (!port.ReadPending) port.StartRead();
                int woke = WaitHandle.WaitAny(new WaitHandle[] { port.ReadWaitHandle, wake }, ProbeMs);
                if (woke == 1)
                {
                    SendWaiting(port);
                    continue;
                }
                bool probed = woke == WaitHandle.WaitTimeout;
                int count = port.FinishRead(buffer, probed);
                // Returning 0 bytes means the host disconnected, even if a probe raced with it.
                // Exit Converse so Serve discards partial Frames and starts fresh with Protocol.Start.
                if (count == 0) throw new IOException("the port ended");
                if (count < 0)
                {
                    if (!lines.Pending)
                    {
                        // Probe the write side only on a clean frame boundary so a reconnected host's
                        // hello can never be swallowed as body bytes of a cancelled transfer.
                        port.WriteAll(Protocol.Hello, 0, Protocol.Hello.Length);
                    }
                    continue;
                }
                lines.Add(buffer, count, h => Received(port, h), TakeDropTarget, (item, valid) => {
                    // Reserved IDs distinguish delayed replies from explicit copies, even
                    // if the application abandoned its read before the last byte arrived.
                    if (item.Id >= (1L << 48))
                    {
                        FinishRequest(valid && Supports(item.Kind) ? item : null);
                        return;
                    }
                    FinishRequest(null);
                    if (item.Kind != Item.Drop && valid && Supports(item.Kind))
                        lock (gate) { waiting = offered = null; }
                    string error = !valid ? "Checksum mismatch" : !Supports(item.Kind) ? "Unsupported format" :
                        fromMac(item) ? null : item.Refusal ?? "Invalid or busy clipboard";
                    Write(port, error == null ? Protocol.Line(new { took = item.Id }) :
                        Protocol.Line(new { refuse = new { id = item.Id, why = error } }));
                });
            }
        }
        finally
        {
            // vioser takes one read at a time: the next conversation's must not find this one there.
            port.AbortRead();
        }
    }

    void Received(OverlappedPort port, IDictionary<string, object> message)
    {
        if (message.ContainsKey("hello"))
        {
            long version;
            object[] advertised;
            lock (gate)
            {
                kinds.Clear();
                if (Protocol.TryGetInt64(message, "hello", out version) && version >= 2 &&
                    Protocol.TryGetArray(message, "kinds", out advertised))
                {
                    foreach (object entry in advertised)
                    {
                        var kind = entry as string;
                        if (!string.IsNullOrEmpty(kind)) kinds.Add(kind);
                    }
                }
            }
        }
        else if (message.ContainsKey("drop") && Supports(Item.Drop))
        {
            IDictionary<string, object> drop;
            long id;
            if (!Protocol.TryGetDict(message, "drop", out drop) ||
                !Protocol.TryGetInt64(drop, "id", out id) || id < 0) return;
            bool cancel;
            if (Protocol.TryGetBool(drop, "cancel", out cancel) && cancel)
            {
                if (pendingDropId == id)
                {
                    pendingDropId = 0;
                    pendingDropTarget = null;
                }
                return;
            }
            FinishRequest(null);
            ExplorerTarget target = ExplorerTarget.Capture();
            if (settleDrop != null) settleDrop(target);
            if (target.SettledFolder != null)
            {
                pendingDropId = id;
                pendingDropTarget = target;
                Write(port, Protocol.Line(new { drop = new { id, folder = target.SettledFolder } }));
            }
            else
            {
                pendingDropId = 0;
                pendingDropTarget = null;
                string why = target.SettleError ?? "Keep the target Explorer tab open and selected";
                Write(port, Protocol.Line(new { refuse = new { id, why } }));
            }
        }
        else if (message.ContainsKey("offer") && Supports("mac-offer"))
        {
            IDictionary<string, object> offer;
            object[] formats;
            long id;
            if (!Protocol.TryGetDict(message, "offer", out offer) ||
                !Protocol.TryGetInt64(offer, "id", out id) || id < (1L << 48) ||
                !Protocol.TryGetArray(offer, "kinds", out formats)) return;
            FinishRequest(null);
            announce(id, formats);
        }
        else if (message.ContainsKey("text"))
        {
            string text;
            if (!Protocol.TryGetString(message, "text", out text) || !ClipboardText.Passes(text)) return;
            long reply;
            if (Protocol.TryGetInt64(message, "reply", out reply))
            {
                FinishRequest(new Item { Id = reply, Text = text });
                return;
            }
            FinishRequest(null);
            lock (gate) { waiting = offered = null; }
            fromMac(new Item { Text = text });
        }
        else if (message.ContainsKey("want"))
        {
            IDictionary<string, object> want;
            long id;
            string kind;
            if (!Protocol.TryGetDict(message, "want", out want) ||
                !Protocol.TryGetInt64(want, "id", out id) ||
                !Protocol.TryGetString(want, "kind", out kind)) return;
            Item current;
            lock (gate) { current = offered; }
            if (current == null || current.Id != id || current.Kind != kind)
            {
                Write(port, Protocol.Line(new { refuse = new { id, why = "No longer available" } }));
                return;
            }
            Write(port, Protocol.Line(new { data = new { id, kind = current.Kind,
                bytes = current.Body.Length, sha256 = Item.Hash(current.Body) } }));
            Write(port, current.Body);
        }
    }

    void SendWaiting(OverlappedPort port)
    {
        Item item;
        long gone;
        byte[] want, ack;
        lock (gate)
        {
            want = wantLine;
            ack = receipt;
            wantLine = receipt = null;
            gone = withdrawn;
            withdrawn = 0;
            item = waiting;
            waiting = null;
            if (item != null && item.Kind != null) offered = item;
        }
        if (ack != null) Write(port, ack);
        if (want != null) Write(port, want);
        if (gone != 0) Write(port, Protocol.Line(new { gone }));
        if (item == null) return;
        Write(port, item.Kind == null ? Protocol.TextLine(item.Text) :
            Protocol.Line(new { offer = new { id = item.Id, kind = item.Kind } }));
    }

    static void Write(OverlappedPort port, byte[] line)
    {
        var patience = Stopwatch.StartNew();
        int at = 0;
        while (at < line.Length)
        {
            int count = Math.Min(WritePieceBytes, line.Length - at);
            try
            {
                at += port.WriteChunk(line, at, count);
                patience.Restart();
            }
            catch (IOException e)
            {
                if (Win32Error(e) != ErrorCantWait || patience.ElapsedMilliseconds > WritePatienceMs) throw;
                Thread.Sleep(WriteRetryMs);
            }
        }
    }

    static int Win32Error(IOException e) { return e.HResult & 0xFFFF; }
}

// The session's clipboard, on the thread that runs the window messages.
sealed class ClipboardWatcher : NativeWindow
{
    const int WmClipboardUpdate = 0x031D;
    // A window that only gets messages: nothing to see, nothing in the taskbar.
    static readonly IntPtr MessageOnly = new IntPtr(-3);
    // Another program may hold the clipboard for a moment.
    const int SetTries = 10;
    const int SetRetryMs = 100;

    readonly MacPort port;
    string stage;
    uint sequence;
    readonly uint ourProcess = (uint)Process.GetCurrentProcess().Id;

    public ClipboardWatcher(MacPort port)
    {
        this.port = port;
        CreateHandle(new CreateParams { Parent = MessageOnly });
        if (!Native.AddClipboardFormatListener(Handle)) throw new Win32Exception();
    }

    protected override void WndProc(ref Message m)
    {
        if (m.Msg == 0x305) { Render(m.WParam.ToInt32()); return; } // WM_RENDERFORMAT
        if (m.Msg == 0x307) { delayed.Clear(); cached = null; } // WM_DESTROYCLIPBOARD
        if (m.Msg == WmClipboardUpdate) Changed();
        base.WndProc(ref m);
    }

    const int UnicodeText = 13, Dib = 8, FileDrop = 15;
    readonly int rtf = DataFormats.GetFormat(DataFormats.Rtf).Id;
    readonly int png = DataFormats.GetFormat("PNG").Id;
    readonly Dictionary<int, string> delayed = new Dictionary<int, string>();
    long offerId;
    Item cached;

    public void Announce(long id, object[] formats)
    {
        var next = new Dictionary<int, string>();
        foreach (object value in formats)
        {
            string kind = value as string;
            if (kind == "text" && !next.ContainsKey(UnicodeText)) next[UnicodeText] = kind;
            if (kind == Item.Rich) next[UnicodeText] = next[rtf] = kind;
            if (kind == Item.Png) next[Dib] = next[png] = kind;
            if (kind == Item.Files) next[FileDrop] = kind;
        }
        if (next.Count == 0 || !Native.OpenClipboard(Handle)) return;
        try
        {
            if (!Native.EmptyClipboard()) return;
            offerId = id;
            cached = null;
            delayed.Clear();
            foreach (var entry in next)
            {
                delayed.Add(entry.Key, entry.Value);
                Native.SetClipboardData(entry.Key, IntPtr.Zero);
            }
        }
        finally { Native.CloseClipboard(); }
    }

    // Windows has already opened the clipboard for the reader. Supply only the
    // requested handle here. A rich or image item may serve two Windows formats.
    void Render(int format)
    {
        string kind;
        if (Native.GetClipboardOwner() != Handle || !delayed.TryGetValue(format, out kind)) return;
        bool first = cached == null;
        bool ok = false;
        try
        {
            if (first) cached = port.Request(offerId, kind);
            if (cached == null || (cached.Kind ?? "text") != kind) return;
            byte[] data = Bytes(cached, format);
            IntPtr block = Native.GlobalAlloc(0x42, new UIntPtr((uint)data.Length));
            if (block == IntPtr.Zero) return;
            try
            {
                IntPtr p = Native.GlobalLock(block);
                if (p == IntPtr.Zero) return;
                try { Marshal.Copy(data, 0, p, data.Length); }
                finally { Native.GlobalUnlock(block); }
                ok = Native.SetClipboardData(format, block) != IntPtr.Zero;
            }
            finally { if (!ok) Native.GlobalFree(block); }
        }
        catch (Exception) { } // An invalid or superseded item leaves the reader empty.
        finally
        {
            if (first)
            {
                if (cached == null) delayed.Clear();
                else if (cached.Kind != null) port.Rendered(offerId, ok);
            }
        }
    }

    byte[] Bytes(Item item, int format)
    {
        if (format == FileDrop)
        {
            string next;
            string[] paths = FileTree.Unpack(item.Body, Path.GetTempPath(), out next);
            FileTree.Remove(stage);
            stage = next;
            // DROPFILES with fWide and a double-NUL-terminated list of absolute paths.
            byte[] names = Encoding.Unicode.GetBytes(string.Join("\0", paths) + "\0\0");
            byte[] drop = new byte[20 + names.Length];
            drop[0] = 20;
            drop[16] = 1;
            Buffer.BlockCopy(names, 0, drop, 20, names.Length);
            return drop;
        }
        if (format == png) return item.Body;
        if (format == Dib)
        {
            using (var picture = item.BitmapFromPng())
            using (var stream = new MemoryStream())
            {
                picture.Save(stream, System.Drawing.Imaging.ImageFormat.Bmp);
                // CF_DIB starts after the 14-byte BITMAPFILEHEADER.
                byte[] dib = new byte[checked((int)stream.Length) - 14];
                Buffer.BlockCopy(stream.GetBuffer(), 14, dib, 0, dib.Length);
                return dib;
            }
        }
        if (item.Kind == Item.Rich)
        {
            int split = Array.IndexOf(item.Body, (byte)0);
            if (split < 1 || item.Body.Length - split - 1 > 4 << 20) throw new InvalidDataException();
            if (format == rtf)
            {
                byte[] raw = new byte[item.Body.Length - split];
                Buffer.BlockCopy(item.Body, split + 1, raw, 0, raw.Length - 1);
                return raw;
            }
            item.Text = Item.Utf8.GetString(item.Body, 0, split);
        }
        if (!ClipboardText.Passes(item.Text)) throw new InvalidDataException();
        return Encoding.Unicode.GetBytes(ClipboardText.ForWindows(item.Text) + "\0");
    }

    void Changed()
    {
        // OLE may issue several notifications for the same clipboard contents,
        // including one while delayed formats are being rendered.
        uint now = Native.GetClipboardSequenceNumber();
        if (SetHere() || now == sequence) return;
        sequence = now;
        try
        {
            if (port.Supports(Item.Files) && Clipboard.ContainsFileDropList())
            {
                var files = Clipboard.GetFileDropList();
                var paths = new string[files.Count];
                files.CopyTo(paths, 0);
                port.Copied(FileTree.Pack(paths, Item.Files));
            }
            else if (Clipboard.ContainsText())
            {
                string text = ClipboardText.ForMac(Clipboard.GetText());
                if (!ClipboardText.Passes(text)) return;
                port.Copied(port.Supports(Item.Rich) && Clipboard.ContainsText(TextDataFormat.Rtf)
                    ? Item.Formatted(text, Clipboard.GetText(TextDataFormat.Rtf)) : new Item { Text = text });
            }
            else if (port.Supports(Item.Png) && Clipboard.ContainsImage())
            {
                using (var picture = Clipboard.GetImage()) port.Copied(Item.Picture(picture));
            }
        }
        catch (Exception) { } // Busy clipboard, unsupported data or unreadable local file.
    }

    bool SetHere()
    {
        IntPtr owner = Native.GetClipboardOwner();
        if (owner == IntPtr.Zero) return false;
        uint process;
        Native.GetWindowThreadProcessId(owner, out process);
        return process == ourProcess;
    }

    public bool Put(Item item)
    {
        string next = null;
        System.Drawing.Bitmap picture = null;
        try
        {
            var data = new DataObject();
            if (item.Kind == Item.Drop)
            {
                item.Refusal = "Keep the target Explorer tab open and selected";
                string target = item.Target.Folder();
                item.Refusal = "Could not copy files to Windows";
                FileTree.Place(item.Body, target, item.Target, delegate {
                    item.Refusal = "Keep the target Explorer tab open and selected";
                }, delegate {
                    item.Refusal = "Could not copy files to Windows";
                });
                return true;
            }
            if (item.Kind == Item.Files)
                data.SetData(DataFormats.FileDrop, FileTree.Unpack(item.Body, Path.GetTempPath(), out next));
            else if (item.Kind == Item.Png)
            {
                picture = item.BitmapFromPng();
                data.SetImage(picture);
                data.SetData("PNG", false, new MemoryStream(item.Body));
            }
            else
            {
                if (item.Kind == Item.Rich)
                {
                    int split = Array.IndexOf(item.Body, (byte)0);
                    if (split < 1 || item.Body.Length - split - 1 > 4 << 20) return false;
                    item.Text = Item.Utf8.GetString(item.Body, 0, split);
                    string rtf = Encoding.Default.GetString(item.Body, split + 1, item.Body.Length - split - 1);
                    if (!rtf.StartsWith(@"{\rtf", StringComparison.Ordinal)) return false;
                    data.SetData(DataFormats.Rtf, false, rtf);
                }
                if (!ClipboardText.Passes(item.Text)) return false;
                data.SetText(ClipboardText.ForWindows(item.Text), TextDataFormat.UnicodeText);
            }
            Clipboard.SetDataObject(data, true, SetTries, SetRetryMs);
            sequence = Native.GetClipboardSequenceNumber();
            FileTree.Remove(stage);
            stage = next;
            next = null;
            return true;
        }
        catch (Exception ex)
        {
            // Diagnostics must not reveal guest paths or clipboard content.
            if (item.Refusal != null)
                item.Refusal += " (" + ex.GetBaseException().HResult.ToString("X8") + ")";
            return false;
        }
        finally
        {
            if (picture != null) picture.Dispose();
            FileTree.Remove(next);
        }
    }
}

static class Native
{
    [DllImport("user32.dll")] public static extern bool OpenClipboard(IntPtr owner);
    [DllImport("user32.dll")] public static extern bool CloseClipboard();
    [DllImport("user32.dll")] public static extern bool EmptyClipboard();
    [DllImport("user32.dll")] public static extern IntPtr SetClipboardData(int format, IntPtr data);
    [DllImport("kernel32.dll")] public static extern IntPtr GlobalAlloc(uint flags, UIntPtr bytes);
    [DllImport("kernel32.dll")] public static extern IntPtr GlobalLock(IntPtr block);
    [DllImport("kernel32.dll")] public static extern bool GlobalUnlock(IntPtr block);
    [DllImport("kernel32.dll")] public static extern IntPtr GlobalFree(IntPtr block);
    [DllImport("user32.dll")] public static extern short GetAsyncKeyState(int key);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern uint GetClipboardSequenceNumber();

    public const uint GenericRead = 0x80000000;
    public const uint GenericWrite = 0x40000000;
    public const uint OpenExisting = 3;
    public const uint FileFlagOverlapped = 0x40000000;

    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    public static extern SafeFileHandle CreateFile(string name, uint access, uint share, IntPtr security,
        uint disposition, uint flags, IntPtr template);

    [DllImport("user32.dll", SetLastError = true)]
    public static extern bool AddClipboardFormatListener(IntPtr window);

    [DllImport("user32.dll")]
    public static extern IntPtr GetClipboardOwner();

    [DllImport("user32.dll")]
    public static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);
}

static class Program
{
    // One helper a session, however often it is started.
    const string OneASession = @"Local\com.ruxn.guesthouse.clipboard";

    [STAThread]
    static void Main()
    {
        bool first;
        using (var once = new Mutex(true, OneASession, out first))
        {
            if (!first) return;
            var windowThread = new WindowsFormsSynchronizationContext();
            ClipboardWatcher watcher = null;
            var port = new MacPort(item => {
                bool accepted = false;
                windowThread.Send(_ => accepted = watcher.Put(item), null);
                return accepted;
            }, (id, formats) => windowThread.Post(_ => watcher.Announce(id, formats), null),
            target => windowThread.Send(_ => target.Settle(), null));
            watcher = new ClipboardWatcher(port);
            using (var edge = new MacEdge(port))
            {
                new Thread(port.Run) { IsBackground = true, Name = "Mac port" }.Start();
                Application.Run();
            }
        }
    }
}

}
