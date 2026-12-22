// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
using System;
using System.Diagnostics;
using System.Runtime.InteropServices;
// The 64-bit D3DKMT structures follow dxmt-win/pvg_kmt.c. Kosmodrom's OPEN
// maps its device page read-only. This monitoring context never submits GPU work.
public static class GhKosmGpu {
    [StructLayout(LayoutKind.Sequential)] struct EnumAdapters { public uint count; public IntPtr array; }
    [StructLayout(LayoutKind.Sequential)] struct AdapterInfo { public uint handle, luidLow, luidHigh, sources, precise; }
    [StructLayout(LayoutKind.Sequential)] struct CreateDevice {
        public IntPtr adapter; public uint flags, handle;
        public IntPtr commands; public uint commandBytes;
        public IntPtr allocations; public uint allocationCount;
        public IntPtr patches; public uint patchCount;
    }
    [StructLayout(LayoutKind.Sequential)] struct Escape {
        public uint adapter, device, type, flags; public IntPtr data; public uint bytes, context;
    }
    [DllImport("gdi32.dll")] static extern int D3DKMTEnumAdapters2(ref EnumAdapters args);
    [DllImport("gdi32.dll")] static extern int D3DKMTCloseAdapter(ref uint handle);
    [DllImport("gdi32.dll")] static extern int D3DKMTCreateDevice(ref CreateDevice args);
    [DllImport("gdi32.dll")] static extern int D3DKMTDestroyDevice(ref uint handle);
    [DllImport("gdi32.dll")] static extern int D3DKMTEscape(ref Escape args);
    // The WDDM driver can tear down mappings when the adapter is stopped. Copy
    // only the ABI fields we need from this process, with a checked read.
    [DllImport("kernel32.dll")] static extern bool ReadProcessMemory(IntPtr self, IntPtr address,
        [Out] byte[] bytes, UIntPtr count, out UIntPtr copied);
    static uint adapter, device;
    static IntPtr page;
    static ushort lastSequence;
    static uint lastEpoch;
    static long changed, retry;
    static readonly Stopwatch clock = Stopwatch.StartNew();

    static void Set(byte[] data, int offset, int value) {
        Buffer.BlockCopy(BitConverter.GetBytes(value), 0, data, offset, 4);
    }
    static bool Send(uint a, uint d, int command, byte[] data) {
        Set(data, 0, 0x44575852); Set(data, 4, 1); Set(data, 8, command); Set(data, 12, -1);
        var pin = GCHandle.Alloc(data, GCHandleType.Pinned);
        try {
            var e = new Escape { adapter = a, device = d, data = pin.AddrOfPinnedObject(), bytes = (uint)data.Length };
            return D3DKMTEscape(ref e) >= 0 && BitConverter.ToUInt32(data, 12) == 0;
        } finally { pin.Free(); }
    }
    static bool Open() {
        if (IntPtr.Size != 8) return false;
        var entries = new AdapterInfo[16];
        var pin = GCHandle.Alloc(entries, GCHandleType.Pinned);
        try {
            var e = new EnumAdapters { count = (uint)entries.Length, array = pin.AddrOfPinnedObject() };
            if (D3DKMTEnumAdapters2(ref e) < 0) return false;
            for (int i = 0; i < e.count && i < entries.Length; i++) {
                uint h = entries[i].handle;
                var info = new byte[304];
                if (adapter == 0 && Send(h, 0, 13, info) && BitConverter.ToUInt32(info, 16) == 1
                    && BitConverter.ToUInt32(info, 20) == 0) adapter = h;
                else D3DKMTCloseAdapter(ref h);
            }
        } finally { pin.Free(); }
        if (adapter == 0) return false;
        var create = new CreateDevice { adapter = new IntPtr((long)adapter) };
        if (D3DKMTCreateDevice(ref create) < 0 || create.handle == 0) { Close(); return false; }
        device = create.handle;
        // ruxnwddm_escape_kosm_open layout; a single queue, one memory slot,
        // 65 event slots (64 reserved gates) and one completion.
        var op = new byte[88];
        Set(op, 16, 0x1000b); Set(op, 24, 1); Set(op, 28, 4096);
        Set(op, 32, 1); Set(op, 36, 65); Set(op, 40, 1);
        if (!Send(adapter, device, 14, op) || BitConverter.ToUInt64(op, 72) < 280) { Close(); return false; }
        page = new IntPtr(BitConverter.ToInt64(op, 64));
        if (page == IntPtr.Zero) { Close(); return false; }
        return true;
    }
    public static void Close() {
        if (device != 0) {
            Send(adapter, device, 19, new byte[16]);
            D3DKMTDestroyDevice(ref device);
            device = 0;
        }
        if (adapter != 0) { D3DKMTCloseAdapter(ref adapter); adapter = 0; }
        page = IntPtr.Zero; changed = -1;
    }
    public static double? Percent() {
        if (page == IntPtr.Zero) {
            if (clock.ElapsedMilliseconds < retry) return null;
            retry = clock.ElapsedMilliseconds + 5000;
            if (!Open()) return null;
            changed = -1;
        }
        var data = new byte[280];
        UIntPtr copied;
        if (!ReadProcessMemory(new IntPtr(-1), page, data, new UIntPtr(280), out copied) ||
            copied.ToUInt64() != 280 || BitConverter.ToUInt32(data, 0) != 0x31524b4b ||
            BitConverter.ToUInt32(data, 4) >> 16 != 1 || BitConverter.ToUInt32(data, 12) != 1) {
            Close(); return null;
        }
        uint epoch = BitConverter.ToUInt32(data, 8);
        ulong word = BitConverter.ToUInt64(data, 272);
        if (word >> 32 != 0x31555047 || (ushort)word > 10000) return null;
        ushort sequence = (ushort)(word >> 16);
        if (changed < 0 || epoch != lastEpoch || sequence != lastSequence) {
            changed = clock.ElapsedMilliseconds; lastEpoch = epoch; lastSequence = sequence;
        } else if (clock.ElapsedMilliseconds - changed > 3000) return null;
        return (ushort)word / 100.0;
    }
}

public static class GuesthouseGpuMonitor {
    public static void Main(string[] args) {
        Console.Title = "Guesthouse GPU";
        Console.WriteLine("Windows 11 - Kosmodrom GPU");
        bool once = args.Length == 1 && args[0] == "--once";
        try {
            do {
                double? sample = GhKosmGpu.Percent();
                string value = sample.HasValue ? sample.Value.ToString("F2") + "%" : "unavailable";
                Console.Write("\rGPU  {0,-14}", value);
                if (!once) System.Threading.Thread.Sleep(1000);
            } while (!once);
            Console.WriteLine();
        } finally { GhKosmGpu.Close(); }
    }
}
