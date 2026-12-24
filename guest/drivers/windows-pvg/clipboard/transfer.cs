// SPDX-License-Identifier: GPL-2.0-or-later
// Compiled together with guesthouse-clipboard.cs by the existing installer.
namespace Guesthouse
{
using System;
using System.Collections.Generic;
using System.Drawing;
using System.IO;
using System.Security.Cryptography;
using System.Text;
using System.Windows.Forms;

sealed class Item
{
    internal const int Limit = 64 << 20;
    internal const string Png = "image/png", Rich = "text/rtf+plain";
    internal const string Files = "files", Drop = "drop", Drag = "drag";
    internal static readonly UTF8Encoding Utf8 = new UTF8Encoding(false, true);
    internal string Kind, Text, Refusal;
    internal byte[] Body;
    internal long Id;
    internal ExplorerTarget Target;
    internal static string Hash(byte[] bytes)
    {
        using (var h = SHA256.Create())
            return BitConverter.ToString(h.ComputeHash(bytes)).Replace("-", "").ToLowerInvariant();
    }

    // Only the plain text prefix is UTF-8. Preserve all RTF escapes and binary bytes.
    internal static Item Formatted(string text, string rtf)
    {
        byte[] prefix = Utf8.GetBytes(text + "\0");
        byte[] raw = Encoding.Default.GetBytes(rtf);
        if (raw.Length > 4 << 20 || !rtf.StartsWith(@"{\rtf", StringComparison.Ordinal))
            return new Item { Text = text };
        Array.Resize(ref prefix, prefix.Length + raw.Length);
        Buffer.BlockCopy(raw, 0, prefix, prefix.Length - raw.Length, raw.Length);
        return new Item { Kind = Rich, Body = prefix, Text = text };
    }

    internal static Item Picture(Image image)
    {
        if (image == null || (long)image.Width * image.Height > 32000000) return null;
        using (var stream = new MemoryStream())
        {
            image.Save(stream, System.Drawing.Imaging.ImageFormat.Png);
            if (stream.Length > Limit) return null;
            return new Item { Kind = Png, Body = stream.ToArray() };
        }
    }

    internal Bitmap BitmapFromPng()
    {
        if (Body.Length < 24 || BitConverter.ToUInt64(Body, 0) != 0x0a1a0a0d474e5089UL)
            throw new InvalidDataException();
        int w = System.Net.IPAddress.NetworkToHostOrder(BitConverter.ToInt32(Body, 16));
        int h = System.Net.IPAddress.NetworkToHostOrder(BitConverter.ToInt32(Body, 20));
        if (w <= 0 || h <= 0 || (long)w * h > 32000000) throw new InvalidDataException();
        using (var stream = new MemoryStream(Body))
        using (var image = Image.FromStream(stream, false, true)) return new Bitmap(image);
    }
}

// Same directory-first records as mac/host/src/guest_files/bundle.rs.
static class FileTree
{
    static void Check(bool ok) { if (!ok) throw new InvalidDataException("Invalid clipboard file tree"); }

    static void Leaf(string name)
    {
        Check(name.Length != 0 && name.Trim() == name && !name.EndsWith(".")
            && name.IndexOfAny(Path.GetInvalidFileNameChars()) < 0 && Item.Utf8.GetByteCount(name) <= 200);
        string stem = name.Split('.')[0].TrimEnd().ToUpperInvariant();
        Check(stem != "CON" && stem != "PRN" && stem != "AUX" && stem != "NUL" &&
              stem != "CONIN$" && stem != "CONOUT$" && !(stem.Length == 4 &&
              (stem.StartsWith("COM") || stem.StartsWith("LPT")) && "123456789¹²³".IndexOf(stem[3]) >= 0));
    }

    static string Candidate(string name, int n)
    {
        if (n == 1) return name;
        string ext = Path.GetExtension(name);
        return name.Substring(0, name.Length - ext.Length) + " (" + n + ")" + ext;
    }

    internal static Item Pack(string[] paths, string kind)
    {
        var roots = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        int entries = 0;
        using (var stream = new MemoryStream())
        using (var writer = new BinaryWriter(stream))
        {
            foreach (string path in paths)
            {
                string name = Path.GetFileName(path);
                int n = 1;
                while (!roots.Add(Candidate(name, n))) n++;
                Append(writer, path, Candidate(name, n), ref entries);
            }
            Check(entries > 0);
            return new Item { Body = stream.ToArray(), Kind = kind };
        }
    }

    static void Append(BinaryWriter writer, string path, string name, ref int count)
    {
        Check(++count <= 100 && name.Split('/').Length <= 32);
        Leaf(Path.GetFileName(name));
        var attr = File.GetAttributes(path);
        Check((attr & FileAttributes.ReparsePoint) == 0);
        bool dir = (attr & FileAttributes.Directory) != 0;
        long size = dir ? -1 : new FileInfo(path).Length;
        byte[] encoded = Item.Utf8.GetBytes(name);
        Check(encoded.Length <= 4096 && size <= Item.Limit &&
            writer.BaseStream.Position + encoded.Length + 8 + Math.Max(0, size) <= Item.Limit);
        writer.Write(encoded.Length);
        writer.Write(encoded);
        writer.Write((int)size);
        if (dir)
        {
            foreach (string child in Directory.EnumerateFileSystemEntries(path))
                Append(writer, child, name + "/" + Path.GetFileName(child), ref count);
        }
        else using (var file = File.OpenRead(path))
        {
            Check(file.Length == size);
            file.CopyTo(writer.BaseStream);
        }
    }

    internal static void Remove(string stage)
    {
        if (stage == null) return;
        try { Directory.Delete(stage, true); } catch (IOException) { } catch (UnauthorizedAccessException) { }
    }

    internal static string[] Unpack(byte[] body, string parent, out string stage)
    {
        Check(body.Length > 0 && body.Length <= Item.Limit);
        var roots = new List<string>();
        var paths = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        stage = Path.Combine(parent, ".guesthouse-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(stage);
        try
        {
            using (var data = new MemoryStream(body))
            using (var reader = new BinaryReader(data))
            {
                while (data.Position < data.Length)
                {
                    int n = reader.ReadInt32();
                    Check(n > 0 && n <= 4096 && paths.Count < 100);
                    string name = Item.Utf8.GetString(reader.ReadBytes(n));
                    string[] parts = name.Split('/');
                    Check(parts.Length <= 32 && paths.Add(name));
                    foreach (string part in parts) Leaf(part);
                    string path = Path.Combine(stage, name.Replace('/', '\\'));
                    Check(Directory.Exists(Path.GetDirectoryName(path)) && !Directory.Exists(path));
                    int size = reader.ReadInt32();
                    if (size == -1) Directory.CreateDirectory(path);
                    else
                    {
                        Check(size >= 0 && size <= data.Length - data.Position);
                        using (var file = File.Open(path, FileMode.CreateNew, FileAccess.Write, FileShare.None))
                            file.Write(body, (int)data.Position, size);
                        data.Position += size;
                    }
                    if (parts.Length == 1) roots.Add(path);
                }
            }
            return roots.ToArray();
        }
        catch { Remove(stage); throw; }
    }

    // Copy only. Rename on collision, including races after the directory listing.
    internal static void Place(byte[] body, string target, ExplorerTarget selection)
    {
        Place(body, target, selection, null, null);
    }

    internal static void Place(byte[] body, string target, ExplorerTarget selection,
        Action beforeVerify, Action afterVerify)
    {
        string stage;
        string[] paths = Unpack(body, target, out stage);
        try
        {
            if (beforeVerify != null) beforeVerify();
            // Explorer may have changed tabs or navigated while the files were being staged.
            if (!String.Equals(target, selection.Folder(), StringComparison.OrdinalIgnoreCase))
                throw new IOException("The drop folder changed");
            if (afterVerify != null) afterVerify();
            foreach (string path in paths)
            {
                for (int n = 1; ; n++)
                {
                    string dest = Path.Combine(target, Candidate(Path.GetFileName(path), n));
                    try
                    {
                        if (Directory.Exists(path)) Directory.Move(path, dest);
                        else File.Move(path, dest);
                        break;
                    }
                    catch (IOException)
                    {
                        if (n >= 1000 || (!File.Exists(dest) && !Directory.Exists(dest))) throw;
                    }
                }
            }
        }
        finally { Remove(stage); }
    }
}

// Explorer's automation objects share one top-level HWND across tabs. Match
// their individual shell browser windows to the front tab, never a title.
sealed class ExplorerTarget
{
    [ComImport, Guid("6D5140C1-7436-11CE-8034-00AA006009FA"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IShellServices
    {
        [PreserveSig] int QueryService(ref Guid service, ref Guid iid, out IShellBrowser browser);
    }

    // Only the first inherited IOleWindow method is needed.
    [ComImport, Guid("000214E2-0000-0000-C000-000000000046"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IShellBrowser
    {
        [PreserveSig] int GetWindow(out IntPtr hwnd);
    }

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string cls, string name);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern int GetClassName(IntPtr hwnd, StringBuilder cls, int size);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr hwnd);

    readonly IntPtr window, tab;
    readonly bool explorer;
    string initialFolder, settleError;

    ExplorerTarget(IntPtr active)
    {
        window = active;
        var cls = new StringBuilder(64);
        if (GetClassName(active, cls, cls.Capacity) == 0) { window = IntPtr.Zero; return; }
        explorer = cls.ToString() == "CabinetWClass" || cls.ToString() == "ExploreWClass";
        if (explorer) tab = SelectedTab(window);
    }

    internal static ExplorerTarget Capture()
    {
        return new ExplorerTarget(Native.GetForegroundWindow());
    }

    internal string SettledFolder { get { return initialFolder; } }
    internal string SettleError { get { return settleError; } }

    // Runs on the STA thread when the host announces a drop, before packing begins.
    internal void Settle()
    {
        try { initialFolder = ResolveFolder(); }
        catch (IOException ex) { settleError = ex.Message; }
        catch (Exception) { settleError = "Cannot resolve Explorer folder"; }
    }

    static IntPtr SelectedTab(IntPtr parent)
    {
        // Windows 11 can keep WS_VISIBLE set on the covered tabs too.
        // FindWindowEx walks siblings in Z order, so only take the front one.
        IntPtr first = FindWindowEx(parent, IntPtr.Zero, "ShellTabWindowClass", null);
        return first == IntPtr.Zero || IsWindowVisible(first) ? first : new IntPtr(-1);
    }

    static IntPtr BrowserWindow(object entry)
    {
        var provider = (IShellServices)entry;
        Guid iid = typeof(IShellBrowser).GUID;
        // Request the individual browser before falling back to SID_STopLevelBrowser.
        Guid service = iid;
        IShellBrowser browser;
        if (provider.QueryService(ref service, ref iid, out browser) != 0 || browser == null)
        {
            service = new Guid("4C96BE40-915C-11CF-99D3-00AA004AE837");
            if (provider.QueryService(ref service, ref iid, out browser) != 0 || browser == null)
                throw new IOException("Explorer tab unavailable");
        }
        IntPtr handle;
        if (browser.GetWindow(out handle) != 0 || handle == IntPtr.Zero)
            throw new IOException("Explorer tab unavailable");
        return handle;
    }

    void CheckActive()
    {
        if (window == IntPtr.Zero || window != Native.GetForegroundWindow() ||
            (explorer && (tab == new IntPtr(-1) || tab != SelectedTab(window))))
            throw new IOException("The drop target changed");
    }

    // COM runs on the clipboard STA: first when the drop is announced, then before writing.
    internal string Folder()
    {
        if (settleError != null) throw new IOException(settleError);
        string path = ResolveFolder();
        if (initialFolder != null && !String.Equals(path, initialFolder, StringComparison.OrdinalIgnoreCase))
            throw new IOException("The drop folder changed");
        return path;
    }

    string ResolveFolder()
    {
        CheckActive();
        if (!explorer) return Environment.GetFolderPath(Environment.SpecialFolder.DesktopDirectory);
        string target = null;
        try
        {
            dynamic shell = Activator.CreateInstance(Type.GetTypeFromProgID("Shell.Application"));
            dynamic windows = shell.Windows();
            int count = windows.Count;
            for (int i = 0; i < count; i++)
            {
                dynamic win = windows.Item(i);
                if (win == null || (long)win.HWND != window.ToInt64()) continue;
                if (tab != IntPtr.Zero && BrowserWindow((object)win) != tab) continue;
                if (target != null) throw new IOException("Ambiguous Explorer tabs");
                // LocationURL may be empty even when Explorer displays a local folder.
                string path = win.Document.Folder.Self.Path;
                if (String.IsNullOrEmpty(path) || path.Length < 3 || path[1] != ':' || path[2] != '\\' ||
                    new DriveInfo(path.Substring(0, 3)).DriveType == DriveType.Network || !Directory.Exists(path))
                    throw new IOException("Expected a local Explorer folder");
                target = path;
            }
        }
        catch (IOException) { throw; }
        catch (Exception ex) { throw new IOException("Cannot resolve Explorer folder", ex); }
        CheckActive();
        if (target == null) throw new IOException("No matching Explorer folder");
        return target;
    }
}
}

namespace Guesthouse
{
using System;
using System.Drawing;
using System.Windows.Forms;

// A small OLE target at the right edge, visible only during a left-button
// gesture near it. Hold over it until the Mac takes over the drag.
sealed class MacEdge : Form
{
    readonly Timer timer = new Timer { Interval = 90 };
    protected override bool ShowWithoutActivation { get { return true; } }

    internal MacEdge(MacPort port)
    {
        FormBorderStyle = FormBorderStyle.None;
        ShowInTaskbar = false;
        TopMost = true;
        StartPosition = FormStartPosition.Manual;
        AllowDrop = true;
        BackColor = Color.MidnightBlue;
        ForeColor = Color.White;
        Paint += (sender, e) => TextRenderer.DrawText(e.Graphics, "Mac →", Font, ClientRectangle,
            ForeColor, TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter);
        timer.Tick += delegate {
            if ((Native.GetAsyncKeyState(1) & 0x8000) == 0 || !port.Supports(Item.Drag))
            {
                if (Visible) Hide();
                return;
            }
            Point p = Cursor.Position;
            Rectangle area = Screen.FromPoint(p).Bounds;
            if (p.X < area.Right - 180 || Math.Abs(p.Y - area.Top - area.Height / 2) > 160)
            {
                if (Visible) Hide();
                return;
            }
            if (!Visible)
            {
                Bounds = new Rectangle(area.Right - 72, area.Top + area.Height / 2 - 80, 72, 160);
                Show();
            }
        };
        DragEnter += (sender, e) => {
            if (!port.Supports(Item.Drag) || (e.AllowedEffect & DragDropEffects.Copy) == 0) return;
            try
            {
                var files = e.Data.GetData(DataFormats.FileDrop, false) as string[];
                if (files == null) return;
                port.Copied(FileTree.Pack(files, Item.Drag));
                e.Effect = DragDropEffects.Copy;
            }
            catch (Exception) { e.Effect = DragDropEffects.None; }
        };
        // The Mac is the sole copy destination. Explorer must never remove its source.
        DragLeave += delegate { port.CancelDrag(); };
        DragDrop += (sender, e) => { port.CancelDrag(); e.Effect = DragDropEffects.None; };
        timer.Start();
    }
}
}
