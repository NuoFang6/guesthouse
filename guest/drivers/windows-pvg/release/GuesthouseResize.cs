// SPDX-License-Identifier: GPL-2.0-or-later
using System;
using System.Runtime.InteropServices;
using System.IO;
using System.Threading;
using Microsoft.Win32;
using Microsoft.Win32.SafeHandles;

public static class GhDispCfg {
    const uint QDC_ALL_PATHS = 1;
    const uint QDC_ONLY_ACTIVE_PATHS = 2;
    const uint PATH_ACTIVE = 1;
    const uint MODE_INVALID = 0xFFFFFFFF;
    const uint SDC_USE_SUPPLIED_DISPLAY_CONFIG = 0x20;
    const uint SDC_APPLY = 0x80;
    const uint SDC_SAVE_TO_DATABASE = 0x200;
    const uint SDC_ALLOW_CHANGES = 0x400;
    const uint GET_ADAPTER_NAME = 4;

    [StructLayout(LayoutKind.Sequential)]
    public struct PathInfo {
        public uint srcLuidLow;
        public int srcLuidHigh;
        public uint srcId;
        public uint srcModeIdx;
        public uint srcStatus;
        public uint tgtLuidLow;
        public int tgtLuidHigh;
        public uint tgtId;
        public uint tgtModeIdx;
        public uint outputTech;
        public uint rotation;
        public uint scaling;
        public uint refreshNum;
        public uint refreshDen;
        public uint scanLine;
        public int targetAvailable;
        public uint tgtStatus;
        public uint flags;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct ModeInfo {
        public uint infoType;
        public uint id;
        public uint luidLow;
        public int luidHigh;
        // DISPLAYCONFIG_MODE_INFO's union is 48 bytes. Keep the whole target mode when
        // passing it back. A source mode's signed desktop position starts at byte 28.
        public uint width, height, pixelFormat;
        public int x, y;
        public uint w5, w6, w7, w8, w9, w10, w11;
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    public struct AdapterName {
        public uint type;
        public uint size;
        public uint luidLow;
        public int luidHigh;
        public uint id;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 128)]
        public string path;
    }

    [DllImport("user32.dll")]
    static extern int GetDisplayConfigBufferSizes(uint flags, out uint numPaths, out uint numModes);

    [DllImport("user32.dll")]
    static extern int QueryDisplayConfig(uint flags, ref uint numPaths, [Out] PathInfo[] paths, ref uint numModes, [Out] ModeInfo[] modes, IntPtr topo);

    [DllImport("user32.dll")]
    static extern int SetDisplayConfig(uint numPaths, [In] PathInfo[] paths, uint numModes, [In] ModeInfo[] modes, uint flags);

    [DllImport("user32.dll")]
    static extern int DisplayConfigGetDeviceInfo(ref AdapterName info);

    static string AdapterPath(uint low, int high) {
        AdapterName name = new AdapterName();
        name.type = GET_ADAPTER_NAME;
        name.size = (uint)Marshal.SizeOf(typeof(AdapterName));
        name.luidLow = low;
        name.luidHigh = high;
        Check(DisplayConfigGetDeviceInfo(ref name), "get adapter name");
        return name.path ?? "";
    }

    static bool IsOurs(uint low, int high) {
        string path = AdapterPath(low, high);
        return path.IndexOf(@"PCI#VEN_1AF4&DEV_10F1", StringComparison.OrdinalIgnoreCase) >= 0;
    }

    static void Check(int result, string operation) {
        if (result != 0) throw new InvalidOperationException(operation + " returned " + result);
    }

    static void Query(uint flags, out PathInfo[] paths, out ModeInfo[] modes) {
        uint pc, mc;
        Check(GetDisplayConfigBufferSizes(flags, out pc, out mc), "size display buffers");
        paths = new PathInfo[Math.Max(pc, 1)];
        modes = new ModeInfo[Math.Max(mc, 1)];
        Check(QueryDisplayConfig(flags, ref pc, paths, ref mc, modes, IntPtr.Zero), "query display paths");
        // The size call gives upper bounds. Only the counts written by the query are valid.
        Array.Resize(ref paths, (int)pc);
        Array.Resize(ref modes, (int)mc);
    }

    static bool Ours(PathInfo p) {
        return IsOurs(p.srcLuidLow, p.srcLuidHigh);
    }

    static readonly object DisplayLock = new object();

    public static void SaveSolo() { ApplySolo(false); }

    static void ApplySolo(bool repair) {
        PathInfo[] paths;
        ModeInfo[] modes;
        Query(QDC_ONLY_ACTIVE_PATHS, out paths, out modes);
        int index = Array.FindIndex(paths, Ours);
        if (repair) {
            // Wait for the Guesthouse mode to be active. A boot or recovery screen may be
            // the only usable output while Windows is loading the graphics driver.
            if (index < 0 || paths.Length != 2) return;
            PathInfo other = paths[1 - index];
            string adapter = AdapterPath(other.srcLuidLow, other.srcLuidHigh);
            if (!adapter.StartsWith(@"\\?\ROOT#BasicDisplay#", StringComparison.OrdinalIgnoreCase)) return;
        }
        if (index < 0) {
            Query(QDC_ALL_PATHS, out paths, out modes);
            index = Array.FindIndex(paths, p => p.targetAvailable != 0 && Ours(p));
            if (index < 0) throw new InvalidOperationException("Guesthouse display is not available yet");
            PathInfo available = paths[index];
            available.flags |= PATH_ACTIVE;
            available.srcModeIdx = available.tgtModeIdx = MODE_INVALID;
            Check(SetDisplayConfig(1, new[] { available }, 0, null,
                SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES), "activate display");
            Query(QDC_ONLY_ACTIVE_PATHS, out paths, out modes);
            index = Array.FindIndex(paths, Ours);
            if (index < 0) throw new InvalidOperationException("Guesthouse display is not active yet");
        }
        PathInfo only = paths[index];
        if (only.srcModeIdx >= modes.Length || only.tgtModeIdx >= modes.Length ||
            modes[only.srcModeIdx].infoType != 1 || modes[only.tgtModeIdx].infoType != 2)
            throw new InvalidOperationException("Guesthouse display modes are not available yet");
        ModeInfo src = modes[only.srcModeIdx], tgt = modes[only.tgtModeIdx];
        src.x = src.y = 0;
        only.srcModeIdx = 0;
        only.tgtModeIdx = 1;
        Check(SetDisplayConfig(1, new[] { only }, 2, new[] { src, tgt },
            SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_SAVE_TO_DATABASE | SDC_ALLOW_CHANGES),
            "save display topology");

        Query(QDC_ONLY_ACTIVE_PATHS, out paths, out modes);
        if (paths.Length != 1 || !Ours(paths[0]) || paths[0].srcModeIdx >= modes.Length)
            throw new InvalidOperationException("Guesthouse display is not the only active display");
        src = modes[paths[0].srcModeIdx];
        if (src.infoType != 1 || src.x != 0 || src.y != 0)
            throw new InvalidOperationException("Guesthouse display is not at the desktop origin");
    }

    // Broadcasts can precede the final mode list. Coalesce them and recheck after
    // Windows has finished re-enumerating the monitor, including at sign-in.
    sealed class Listener : System.Windows.Forms.Form {
        readonly System.Windows.Forms.Timer timer = new System.Windows.Forms.Timer();
        int remaining;
        public Listener() {
            timer.Tick += delegate {
                try { lock (DisplayLock) ApplySolo(true); } catch (InvalidOperationException) { }
                if (--remaining <= 0) timer.Stop();
                else timer.Interval = 700;
            };
            Schedule();
        }
        void Schedule() {
            remaining = 8;
            timer.Interval = 150;
            timer.Start();
        }
        protected override void WndProc(ref System.Windows.Forms.Message m) {
            base.WndProc(ref m);
            if (m.Msg == 0x007e || m.Msg == 0x0219) Schedule(); // WM_DISPLAYCHANGE, WM_DEVICECHANGE
        }
    }

    const uint SDC_FORCE_MODE_ENUMERATION = 0x1000;
    const string KeyName = @"SYSTEM\CurrentControlSet\Services\ruxnwddm\Parameters\Display";

    [DllImport("advapi32.dll")]
    static extern int RegNotifyChangeKeyValue(SafeRegistryHandle key, bool subtree, uint filter,
                                               SafeWaitHandle signal, bool asynchronous);

    static bool Apply(byte[] request) {
        if (request == null || request.Length != 12) return true;
        uint width = BitConverter.ToUInt32(request, 0);
        uint height = BitConverter.ToUInt32(request, 4);
        uint hz = BitConverter.ToUInt32(request, 8);
        if (width == 0 || height == 0 || hz == 0) return true;
        PathInfo[] paths;
        ModeInfo[] modes;
        Query(QDC_ONLY_ACTIVE_PATHS, out paths, out modes);
        if (paths.Length != 1) return false;
        PathInfo path = paths[0];
        if (AdapterPath(path.srcLuidLow, path.srcLuidHigh).IndexOf(@"PCI#VEN_1AF4&DEV_10F1", StringComparison.OrdinalIgnoreCase) < 0 || path.srcModeIdx >= modes.Length) return false;
        ModeInfo src = modes[path.srcModeIdx];
        if (src.width == width && src.height == height && path.refreshDen != 0 &&
            Math.Round((double)path.refreshNum / path.refreshDen) == hz) return true;
        src.width = width;
        src.height = height;
        path.srcModeIdx = 0;
        path.tgtModeIdx = MODE_INVALID;
        path.refreshNum = hz;
        path.refreshDen = 1;
        return SetDisplayConfig(1, new[] {path}, 1, new[] {src},
            SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_APPLY | SDC_FORCE_MODE_ENUMERATION) == 0;
    }

    static void Watch(RegistryKey key) {
        using (var changed = new AutoResetEvent(false)) {
            while (RegNotifyChangeKeyValue(key.Handle, false, 4 /* REG_NOTIFY_CHANGE_LAST_SET */,
                                           changed.SafeWaitHandle, true) == 0) {
                // Arm before reading. A new resize interrupts any retry of the previous mode.
                int retryMs = 120;
                for (;;) {
                    bool applied = false;
                    try {
                        lock (DisplayLock) applied = Apply(key.GetValue("ResizeMode") as byte[]);
                    } catch (InvalidOperationException) { }
                    // Sign-in or a transient display reconfiguration can outlast the first attempt.
                    if (changed.WaitOne(applied ? Timeout.Infinite : retryMs)) break;
                    retryMs = Math.Min(5000, retryMs * 2);
                }
            }
        }
    }

    static void WatchRequests() {
        for (;;) {
            try {
                using (var key = Registry.LocalMachine.OpenSubKey(KeyName))
                    if (key != null) Watch(key);
            } catch (IOException) { }
            catch (UnauthorizedAccessException) { }
            Thread.Sleep(2000);
        }
    }

    [STAThread]
    public static void Main() {
        using (var instance = new Mutex(false, @"Local\GuesthouseWddmResize")) {
            try {
                if (!instance.WaitOne(2000)) return;
            } catch (AbandonedMutexException) { }
            var requests = new Thread(WatchRequests);
            requests.IsBackground = true;
            requests.Start();
            using (var listener = new Listener()) {
                // A hidden top-level window receives Windows display-change broadcasts.
                var handle = listener.Handle;
                System.Windows.Forms.Application.Run();
            }
        }
    }
}
