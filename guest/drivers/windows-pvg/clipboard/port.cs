// SPDX-License-Identifier: GPL-2.0-or-later
// Raw overlapped Win32 port I/O for guesthouse-clipboard.cs.
//
// .NET Framework's async FileStream silently turns ERROR_BROKEN_PIPE (109) and
// ERROR_NO_DATA (232) into success inside FileStreamAsyncResult.AsyncFSCallback.
// Reading and writing with ReadFile/WriteFile/GetOverlappedResult directly keeps
// the exact Win32 error code on kosmstream.sys 1.0.2.0, 1.0.3.0, and vioser.sys.
// Compiled together with guesthouse-clipboard.cs (C# 5 only).
namespace Guesthouse
{
using System;
using System.ComponentModel;
using System.IO;
using System.Runtime.InteropServices;
using System.Threading;
using Microsoft.Win32.SafeHandles;

sealed class OverlappedPort : IDisposable
{
    const int ErrorIoPending = 997;
    const int ErrorOperationAborted = 995;

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool ReadFile(SafeFileHandle file, IntPtr buffer, uint length, out uint read, IntPtr overlapped);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool WriteFile(SafeFileHandle file, IntPtr buffer, uint length, out uint written, IntPtr overlapped);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool GetOverlappedResult(SafeFileHandle file, IntPtr overlapped, out uint transferred, bool wait);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool CancelIoEx(SafeFileHandle file, IntPtr overlapped);

    readonly SafeFileHandle handle;
    readonly int readBufferSize;
    readonly ManualResetEvent readEvent = new ManualResetEvent(false);
    readonly ManualResetEvent writeEvent = new ManualResetEvent(false);
    IntPtr readBuf, readOv, writeOv;
    bool readPending, readAsync, readSync, disposed;
    int readSyncBytes, readSyncError;

    public OverlappedPort(SafeFileHandle handle, int readBufferBytes)
    {
        this.handle = handle;
        readBufferSize = readBufferBytes;
        try
        {
            int ovSize = Marshal.SizeOf(typeof(NativeOverlapped));
            readBuf = Marshal.AllocHGlobal(readBufferBytes);
            readOv = Marshal.AllocHGlobal(ovSize);
            writeOv = Marshal.AllocHGlobal(ovSize);
        }
        catch
        {
            Dispose();
            throw;
        }
    }

    public WaitHandle ReadWaitHandle { get { return readEvent; } }
    public bool ReadPending { get { return readPending; } }

    public void StartRead()
    {
        if (readPending) return;
        readSync = false;
        readAsync = false;
        readSyncBytes = 0;
        readSyncError = 0;
        readEvent.Reset();
        var ov = new NativeOverlapped { EventHandle = readEvent.SafeWaitHandle.DangerousGetHandle() };
        Marshal.StructureToPtr(ov, readOv, false);
        uint got;
        bool ok = ReadFile(handle, readBuf, (uint)readBufferSize, out got, readOv);
        GC.KeepAlive(readEvent);
        if (ok)
        {
            readPending = true;
            readSync = true;
            readSyncBytes = (int)got;
            readEvent.Set();
            return;
        }
        int err = Marshal.GetLastWin32Error();
        if (err == ErrorIoPending)
        {
            readPending = true;
            readAsync = true;
            return;
        }
        readPending = true;
        readSync = true;
        readSyncError = err;
        readEvent.Set();
    }

    public int FinishRead(byte[] dest, bool probed)
    {
        if (readSync)
        {
            int bytes = readSyncBytes;
            int err = readSyncError;
            readPending = false;
            readSync = false;
            readSyncBytes = 0;
            readSyncError = 0;
            if (err != 0)
            {
                if (probed && err == ErrorOperationAborted) return -1;
                throw Win32IOException(err);
            }
            if (bytes > 0) Marshal.Copy(readBuf, dest, 0, bytes);
            return bytes;
        }
        if (readAsync)
        {
            if (probed) CancelIoEx(handle, readOv);
            uint got;
            bool ok = GetOverlappedResult(handle, readOv, out got, true);
            int err = ok ? 0 : Marshal.GetLastWin32Error();
            GC.KeepAlive(readEvent);
            readPending = false;
            readAsync = false;
            if (!ok)
            {
                if (probed && err == ErrorOperationAborted) return -1;
                throw Win32IOException(err);
            }
            if (got > 0) Marshal.Copy(readBuf, dest, 0, (int)got);
            return (int)got;
        }
        return -1;
    }

    public void AbortRead()
    {
        if (!readPending) return;
        if (readAsync)
        {
            CancelIoEx(handle, readOv);
            uint unused;
            GetOverlappedResult(handle, readOv, out unused, true);
            GC.KeepAlive(readEvent);
        }
        readPending = false;
        readAsync = false;
        readSync = false;
        readSyncBytes = 0;
        readSyncError = 0;
    }

    public int WriteChunk(byte[] data, int offset, int count)
    {
        if (count == 0) return 0;
        GCHandle pin = GCHandle.Alloc(data, GCHandleType.Pinned);
        try
        {
            writeEvent.Reset();
            var ov = new NativeOverlapped { EventHandle = writeEvent.SafeWaitHandle.DangerousGetHandle() };
            Marshal.StructureToPtr(ov, writeOv, false);
            uint wrote;
            bool ok = WriteFile(handle, IntPtr.Add(pin.AddrOfPinnedObject(), offset), (uint)count, out wrote, writeOv);
            if (!ok)
            {
                int err = Marshal.GetLastWin32Error();
                if (err != ErrorIoPending) throw Win32IOException(err);
                ok = GetOverlappedResult(handle, writeOv, out wrote, true);
                if (!ok) throw Win32IOException(Marshal.GetLastWin32Error());
            }
            GC.KeepAlive(writeEvent);
            if (wrote == 0) throw new IOException("short write");
            return (int)wrote;
        }
        finally
        {
            pin.Free();
        }
    }

    public void WriteAll(byte[] data, int offset, int count)
    {
        int at = 0;
        while (at < count) at += WriteChunk(data, offset + at, count - at);
    }

    static IOException Win32IOException(int err)
    {
        return new IOException(new Win32Exception(err).Message, unchecked((int)(0x80070000u | ((uint)err & 0xFFFFu))));
    }

    public void Dispose()
    {
        if (disposed) return;
        disposed = true;
        AbortRead();
        if (handle != null) handle.Dispose();
        readEvent.Dispose();
        writeEvent.Dispose();
        if (readBuf != IntPtr.Zero) { Marshal.FreeHGlobal(readBuf); readBuf = IntPtr.Zero; }
        if (readOv != IntPtr.Zero) { Marshal.FreeHGlobal(readOv); readOv = IntPtr.Zero; }
        if (writeOv != IntPtr.Zero) { Marshal.FreeHGlobal(writeOv); writeOv = IntPtr.Zero; }
    }
}

}
