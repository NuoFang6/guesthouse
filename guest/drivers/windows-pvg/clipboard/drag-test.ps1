# Usage: powershell.exe -NoProfile -STA -File drag-test.ps1 on the disposable Windows test stick.
# SPDX-License-Identifier: GPL-2.0-or-later
# The normal signed-in Explorer user runs this after the helper was installed by the fixture.
# The Mac sends a drop after GH_EXPLORER_READY and replies GH_DRAG_RECEIVED after validating the return tree.
param([switch]$Viewer, [switch]$Tabs, [string]$StandardSid)
$ErrorActionPreference = 'Stop'
$log = Join-Path $PSScriptRoot 'RESULT.LOG'
function Record-Drag([string]$message) {
    [IO.File]::AppendAllText($log, "$message`r`n", [Text.Encoding]::ASCII)
}

function Check-Originals {
    if ([IO.File]::ReadAllText("$root\probe.bin") -cne 'KEEP' -or
        [IO.File]::ReadAllText("$root\Folder\keep.txt") -cne 'KEEP') {
        throw 'original contents changed'
    }
}

function Get-TestWindow([string]$expected = $root) {
    $items = @($shell.Windows() | Where-Object {
        $path = $_.Document.Folder.Self.Path
        Record-Drag ("Window " + $_.HWND + " displays " + $path)
        $path -eq $expected
    })
    if ($items.Count -ne 1) { throw 'expected one Explorer window on the new target' }
    $items[0]
}

function Confirm-SelectedFolder([string]$expected) {
    if (![DropGesture]::Active($hwnd)) { throw 'Explorer lost focus during tab test' }
    $entries = @($shell.Windows() | Where-Object { $_.HWND -eq $hwnd.ToInt64() })
    $paths = @($entries | ForEach-Object { $_.Document.Folder.Self.Path })
    Record-Drag ("Tabs on HWND $hwnd " + ($paths -join ' | '))
    if ($paths.Count -ne 2 -or $paths -notcontains $root -or $paths -notcontains $decoy) {
        throw 'two local tabs expected in the same window'
    }
    # Check the production target independently of the actual drop and its file watcher.
    $selection = $capture.Invoke($null, $null)
    $browserWindow = $type.GetMethod('BrowserWindow', [Reflection.BindingFlags]'Static,NonPublic')
    $tabField = $type.GetField('tab', [Reflection.BindingFlags]'Instance,NonPublic')
    $tabHandle = $tabField.GetValue($selection)
    Record-Drag "Front tab handle $tabHandle"
    foreach ($entry in $entries) {
        try {
            $handle = $browserWindow.Invoke($null, [object[]]@($entry.PSObject.BaseObject))
            Record-Drag "Browser handle $handle displays $($entry.Document.Folder.Self.Path)"
        } catch { Record-Drag ("Browser probe " + $_.Exception.GetBaseException().Message) }
    }
    $found = $resolve.Invoke($selection, $null)
    if ($found -ne $expected) { throw "selected folder mismatch $found" }
    Record-Drag "PASS selected tab $found"
    return $selection
}

function Switch-TestTab {
    if (![DropGesture]::Active($hwnd)) { throw 'lost Explorer focus' }
    [Windows.Forms.SendKeys]::SendWait('^{TAB}')
    Start-Sleep -Milliseconds 1200
}

function Test-ExplorerTabs {
    $assembly = [Reflection.Assembly]::Load([IO.File]::ReadAllBytes($program))
    $type = $assembly.GetType('Guesthouse.ExplorerTarget', $true)
    $capture = $type.GetMethod('Capture', [Reflection.BindingFlags]'Static,NonPublic')
    $resolve = $type.GetMethod('Folder', [Reflection.BindingFlags]'Instance,NonPublic')
    $single = $capture.Invoke($null, $null)
    if ($resolve.Invoke($single, $null) -ne $decoy) { throw 'single-tab target mismatch' }
    Record-Drag 'PASS single-tab target'
    [Windows.Forms.SendKeys]::SendWait('^t')
    Start-Sleep -Seconds 6
    if (![DropGesture]::Active($hwnd)) { throw 'new tab lost Explorer focus' }
    # Address-bar keystrokes can be lost while Explorer loads Home on first sign-in.
    # Navigate only the newly opened tab in our fixture window.
    $newTab = @($shell.Windows() | Where-Object {
        $_.HWND -eq $hwnd.ToInt64() -and $_.Document.Folder.Self.Path -ne $decoy
    })
    if ($newTab.Count -ne 1) { throw 'new tab missing in the test window' }
    $newTab[0].Navigate($root)
    Start-Sleep -Seconds 6
    $second = Confirm-SelectedFolder $root
    Switch-TestTab
    $null = Confirm-SelectedFolder $decoy
    $rejected = $false
    try { $null = $resolve.Invoke($second, $null) } catch {
        if ($_.Exception.GetBaseException().Message -eq 'The drop target changed') { $rejected = $true }
        else { throw }
    }
    if (!$rejected) { throw 'stale tab accepted after switching' }
    Record-Drag 'PASS old target rejected after tab switch'
    Switch-TestTab
    $null = Confirm-SelectedFolder $root
}

function Check-InactiveTab {
    if (!$Tabs) { return }
    if ([IO.Directory]::GetFileSystemEntries($decoy).Length -ne 1 -or
        [IO.File]::ReadAllText("$decoy\sentinel.txt") -cne 'UNCHANGED') {
        throw 'inactive tab contents changed'
    }
    Record-Drag 'PASS inactive tab untouched'
}

function Start-ExplorerDrag {
    Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes,WindowsBase
    $document = $window.Document
    $folder = $document.Folder.ParseName('Folder')
    $file = $document.Folder.ParseName('probe.bin')
    if (!$folder -or !$file) { throw 'Explorer cannot find original items' }
    # Select both by their shell identity, independent of sort order or hidden extensions.
    $document.SelectItem($folder, 29)
    $document.SelectItem($file, 9)
    Start-Sleep -Milliseconds 400
    $selected = @($document.SelectedItems() | ForEach-Object { $_.Path })
    if ($selected.Count -ne 2 -or $selected -notcontains "$root\Folder" -or
        $selected -notcontains "$root\probe.bin") { throw 'Explorer selection did not match' }
    $explorer = [Windows.Automation.AutomationElement]::FromHandle($hwnd)
    $condition = New-Object Windows.Automation.PropertyCondition -ArgumentList @(
        [Windows.Automation.AutomationElement]::NameProperty, 'Folder'
    )
    $elements = $explorer.FindAll([Windows.Automation.TreeScope]::Descendants, $condition)
    $row = $elements | Where-Object {
        $_.Current.ControlType -eq [Windows.Automation.ControlType]::ListItem -and !$_.Current.IsOffscreen
    } | Select-Object -First 1
    if (!$row) { throw 'Folder row unavailable to UI Automation' }
    $rect = $row.Current.BoundingRectangle
    $x = [int]($rect.Left + [Math]::Min(48.0, $rect.Width / 2))
    $y = [int]($rect.Top + $rect.Height / 2)
    Record-Drag "Explorer selected probe.bin and Folder, dragging at $x,$y"
    if ($Viewer) {
        if (![DropGesture]::Active($hwnd)) { throw 'Explorer lost focus before the gesture' }
        $bounds = [Windows.Forms.Screen]::PrimaryScreen.Bounds
        $pos = "GH_DRAG_POS $x $y $($bounds.Width) $($bounds.Height)"
        Record-Drag "Viewer drives the mouse, sending $pos"
        [Windows.Forms.Clipboard]::SetText($pos)
        [DropGesture]::WaitForFinder()
    } else {
        [DropGesture]::FromExplorer($hwnd, $x, $y, $helper.Id)
    }
}

$root = $null
$decoy = $null
$window = $null
$helper = $null
$passed = $false
try {
    if (!(Test-Path -LiteralPath (Join-Path $PSScriptRoot 'GHRUN.TXT'))) { throw 'test stick required' }
    if ([Threading.Thread]::CurrentThread.ApartmentState -ne 'STA') { throw 'STA required' }
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal $identity
    if ($principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'run in the normal desktop session without elevation'
    }
    Record-Drag 'Normal interactive user, STA'
    if ($StandardSid) {
        if ($identity.User.Value -ne $StandardSid -or
            ($identity.Groups.Value -contains 'S-1-5-32-544') -or
            ($identity.Groups.Value -notcontains 'S-1-5-32-545')) { throw 'wrong standard user token' }
        $session = (Get-Process -Id $PID).SessionId
        $running = @(Get-Process -Name guesthouse-clipboard | Where-Object { $_.SessionId -eq $session })
        if ($running.Count -ne 1) { throw 'expected one auto-started helper' }
        Record-Drag "PASS interactive standard account $StandardSid session $session helper $($running[0].Id)"
    }
    Add-Type -AssemblyName System.Windows.Forms,System.Drawing
    Add-Type -ReferencedAssemblies System.Windows.Forms,System.Drawing,System.Core.dll -TypeDefinition @'
using System;
using System.IO;
using System.Drawing;
using System.Windows.Forms;
using System.Runtime.InteropServices;

public static class DropGesture {
    [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr window);
    [DllImport("user32.dll")] static extern bool ShowWindow(IntPtr window, int cmd);
    [DllImport("user32.dll")] static extern IntPtr WindowFromPoint(Point p);
    delegate bool WindowVisitor(IntPtr hwnd, IntPtr context);
    [StructLayout(LayoutKind.Sequential)] struct Bounds { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] static extern bool EnumWindows(WindowVisitor visitor, IntPtr context);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr hwnd, out Bounds bounds);
    [DllImport("user32.dll")] static extern IntPtr GetAncestor(IntPtr h, uint which);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll")] static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
    [DllImport("user32.dll")] static extern int GetSystemMetrics(int index);
    [DllImport("user32.dll")] static extern void mouse_event(uint flags, uint x, uint y, uint data, UIntPtr info);
    [DllImport("user32.dll")] static extern void keybd_event(byte key, byte scan, uint flags, UIntPtr info);

    public static void Focus(IntPtr window) {
        SetThreadDpiAwarenessContext(new IntPtr(-4));
        ShowWindow(window, 3);
        SetForegroundWindow(window);
    }
    public static void CaptureActiveWindow(IntPtr window) {
        if (!Active(window)) throw new Exception("Explorer lost focus before Alt+PrintScreen");
        keybd_event(18, 0, 0, UIntPtr.Zero);
        try {
            keybd_event(44, 0, 0, UIntPtr.Zero);
            keybd_event(44, 0, 2, UIntPtr.Zero);
        } finally { keybd_event(18, 0, 2, UIntPtr.Zero); }
    }

    public static bool Active(IntPtr window) { return GetForegroundWindow() == window; }

    public static bool Receive(string root, string program, bool signIn, out System.Diagnostics.Process process) {
        using (var ready = new System.Threading.ManualResetEvent(false))
        using (var watch = new FileSystemWatcher(root)) {
            Action check = delegate {
                if (File.Exists(Path.Combine(root, "probe (2).bin")) &&
                    Directory.Exists(Path.Combine(root, "Folder (2)"))) ready.Set();
            };
            watch.Created += delegate { check(); };
            watch.Renamed += delegate { check(); };
            watch.EnableRaisingEvents = true;
            // The sign-in Run key may already have launched the freshly installed helper.
            int session = System.Diagnostics.Process.GetCurrentProcess().SessionId;
            var helpers = Array.FindAll(System.Diagnostics.Process.GetProcessesByName("guesthouse-clipboard"),
                p => p.SessionId == session);
            if (signIn && helpers.Length != 1) throw new Exception("sign-in helper missing");
            process = helpers.Length == 0 ? System.Diagnostics.Process.Start(program) : helpers[0];
            if (helpers.Length > 1 || !String.Equals(process.MainModule.FileName, program,
                StringComparison.OrdinalIgnoreCase)) throw new Exception("unexpected helper");
            System.Threading.Thread.Sleep(3500);
            if (process.HasExited) throw new Exception("helper already exited");
            if (!signIn) {
                // Reopen the same port while the Mac stays connected. A restarted
                // helper must renegotiate formats before it can accept the drop.
                process.Kill();
                if (!process.WaitForExit(3000)) throw new Exception("old helper still running");
                process.Dispose();
                process = System.Diagnostics.Process.Start(program);
                System.Threading.Thread.Sleep(3500);
                if (process.HasExited) throw new Exception("restarted helper exited");
            }
            Clipboard.SetText("GH_EXPLORER_READY");
            return ready.WaitOne(35000);
        }
    }

    sealed class FinderAck : NativeWindow, IDisposable {
        [DllImport("user32.dll")] static extern bool AddClipboardFormatListener(IntPtr window);
        [DllImport("user32.dll")] static extern bool RemoveClipboardFormatListener(IntPtr window);

        public FinderAck() {
            CreateHandle(new CreateParams { Parent = new IntPtr(-3) });
            if (!AddClipboardFormatListener(Handle)) throw new Exception("clipboard listener unavailable");
        }
        protected override void WndProc(ref Message message) {
            if (message.Msg == 0x031D && Clipboard.GetText() == "GH_DRAG_RECEIVED")
                Application.ExitThread();
            base.WndProc(ref message);
        }
        public void Dispose() {
            RemoveClipboardFormatListener(Handle);
            DestroyHandle();
        }
    }

    public static void WaitForFinder() {
        using (var ack = new FinderAck())
        using (var timer = new Timer { Interval = 24000 }) {
            timer.Tick += delegate { Application.ExitThread(); };
            timer.Start();
            if (Clipboard.GetText() != "GH_DRAG_RECEIVED") Application.Run();
        }
    }

    public static void CheckBytes(string path) {
        byte[] b = File.ReadAllBytes(path);
        if (b.Length != 262144) throw new Exception("wrong length");
        for (int i = 0; i < b.Length; i++)
            if (b[i] != i % 251) throw new Exception("wrong bytes");
    }

    static int Width { get { return GetSystemMetrics(0); } }
    static int Middle { get { return GetSystemMetrics(1) / 2; } }
    static void Move(int x, int y) {
        mouse_event(0x8001, (uint)(65535.0*x/(Width-1)), (uint)(65535.0*y/(GetSystemMetrics(1)-1)), 0, UIntPtr.Zero);
    }
    static void End(bool cancel) {
        if (cancel) {
            keybd_event(27,0,0,UIntPtr.Zero);
            keybd_event(27,0,2,UIntPtr.Zero);
        }
        mouse_event(4,0,0,0,UIntPtr.Zero);
    }
    static bool Enter(int pid) {
        // The drag image can cover the point. Check the visible target itself.
        bool shown = false;
        EnumWindows(delegate(IntPtr window, IntPtr context) {
            uint owner;
            Bounds bounds;
            GetWindowThreadProcessId(window, out owner);
            if (owner == pid && IsWindowVisible(window) && GetWindowRect(window, out bounds))
                shown = bounds.Left <= Width-35 && bounds.Right > Width-20 &&
                    bounds.Top <= Middle && bounds.Bottom > Middle;
            return !shown;
        }, IntPtr.Zero);
        if (!shown) return false;
        Move(Width-35, Middle);
        System.Threading.Thread.Sleep(200);
        Move(Width-20, Middle);
        return true;
    }
    public static void FromExplorer(IntPtr hwnd, int x, int y, int pid) {
        if (!Active(hwnd) || GetAncestor(WindowFromPoint(new Point(x,y)),2) != hwnd)
            throw new Exception("Explorer lost focus or row obscured");
        Move(x,y);
        System.Threading.Thread.Sleep(120);
        bool entered = false;
        try {
            mouse_event(2,0,0,0,UIntPtr.Zero);
            System.Threading.Thread.Sleep(160);
            Move(x+18,y+4);
            System.Threading.Thread.Sleep(360);
            Move(Width-130, Middle);
            // The first appearance creates the native OLE target on a cold desktop.
            System.Threading.Thread.Sleep(2400);
            entered = Enter(pid);
            if (!entered) throw new Exception("Mac edge missing");
            System.Threading.Thread.Sleep(5000);
        } finally { End(!entered); }
    }

}
'@
    $root = Join-Path $env:TEMP ('GH-Drop-' + [Guid]::NewGuid().ToString('N'))
    [void][IO.Directory]::CreateDirectory("$root\Folder")
    [IO.File]::WriteAllText("$root\probe.bin", 'KEEP', [Text.Encoding]::ASCII)
    [IO.File]::WriteAllText("$root\Folder\keep.txt", 'KEEP', [Text.Encoding]::ASCII)
    $shell = New-Object -ComObject Shell.Application
    $root = $shell.NameSpace($root).Self.Path
    $program = Join-Path $env:ProgramFiles 'Guesthouse\guesthouse-clipboard.exe'
    $first = $root
    if ($Tabs) {
        $decoy = Join-Path $env:TEMP ('GH-Other-' + [Guid]::NewGuid().ToString('N'))
        [void][IO.Directory]::CreateDirectory($decoy)
        [IO.File]::WriteAllText("$decoy\sentinel.txt", 'UNCHANGED')
        $decoy = $shell.NameSpace($decoy).Self.Path
        $first = $decoy
    }
    $shell.Open($first)
    Start-Sleep -Seconds 14
    $window = Get-TestWindow $first
    $hwnd = [IntPtr][long]$window.HWND
    [DropGesture]::Focus($hwnd)
    Start-Sleep -Milliseconds 600
    if (![DropGesture]::Active($hwnd)) { throw 'Explorer did not take focus' }
    $initial = @($shell.Windows() | Where-Object { $_.HWND -eq $window.HWND })
    if ($initial.Count -ne 1) { throw 'unexpected tabs in new window' }
    if ($Tabs) {
        Test-ExplorerTabs
        $window = Get-TestWindow $root
    }
    Record-Drag "Explorer ready and foreground HWND $hwnd"
    if ($Viewer) {
        $signal = [IO.File]::OpenWrite((Join-Path $PSScriptRoot 'SYNC.TXT'))
        try { $signal.WriteByte(86); $signal.Flush($true) } finally { $signal.Dispose() }
        Start-Sleep -Seconds 4
    }
    if (![DropGesture]::Receive($root, $program, [bool]$StandardSid, [ref]$helper)) {
        throw 'No complete conflict-renamed tree in active Explorer target within 35 seconds'
    }
    if ($StandardSid -and $helper.Id -ne $running[0].Id) { throw 'sign-in helper changed during transfer' }
    [DropGesture]::CheckBytes("$root\probe (2).bin")
    if ([IO.File]::ReadAllText("$root\Folder (2)\nested.txt") -cne 'into Windows' -or
        [IO.Directory]::GetFileSystemEntries("$root\Folder (2)\empty").Length -ne 0) {
        throw 'bad nested content or nonempty directory'
    }
    Check-Originals
    Check-InactiveTab
    Record-Drag 'PASS Mac to Explorer, both conflicts, 262144 bytes, nested file, empty directory, originals intact'
    [void][IO.Directory]::CreateDirectory("$root\Folder\empty")
    Start-Sleep -Milliseconds 800
    Start-ExplorerDrag
    Start-Sleep -Milliseconds 300
    if ([Windows.Forms.Clipboard]::GetText() -cne 'GH_DRAG_RECEIVED') { throw 'Missing Mac acknowledgement' }
    Check-Originals
    if ([IO.Directory]::GetFileSystemEntries("$root\Folder\empty").Length -ne 0) { throw 'source folder changed' }
    Check-InactiveTab
    if ($StandardSid -and $helper.HasExited) { throw 'sign-in helper stopped during transfer' }
    Record-Drag "PASS Explorer to Mac, originals intact"
    if ($Viewer) {
        if ($Tabs) {
            [DropGesture]::CaptureActiveWindow($hwnd)
            Start-Sleep -Seconds 2
            $image = [Windows.Forms.Clipboard]::GetImage()
            if (!$image) { throw 'Alt+PrintScreen produced no image' }
            Record-Drag "PASS Alt+PrintScreen $($image.Width)x$($image.Height)"
            $image.Dispose()
            Start-Sleep -Seconds 4
        }
        [Windows.Forms.Clipboard]::SetText("GH_TEST_DONE")
        Start-Sleep -Seconds 3
    } else {
        $bounds = [Windows.Forms.Screen]::PrimaryScreen.Bounds
        $bitmap = New-Object Drawing.Bitmap $bounds.Width, $bounds.Height
        $graphics = [Drawing.Graphics]::FromImage($bitmap)
        try {
            $graphics.CopyFromScreen($bounds.Location, [Drawing.Point]::Empty, $bounds.Size)
            [Windows.Forms.Clipboard]::SetImage($bitmap)
        } finally { $graphics.Dispose(); $bitmap.Dispose() }
        Start-Sleep -Seconds 4
        if ([Windows.Forms.Clipboard]::GetText() -cne 'GH_SCREEN_RECEIVED') { throw 'Missing screenshot confirmation' }
        Record-Drag 'PASS screenshot to Mac'
    }
    $passed = $true
} catch {
    Record-Drag ("FAIL line " + $_.InvocationInfo.ScriptLineNumber + " " + $_.Exception.GetBaseException().Message)
} finally {
    if (!$StandardSid -and $helper -and !$helper.HasExited) { $helper.Kill(); [void]$helper.WaitForExit(3000) }
    if ($window -and $window.Document.Folder.Self.Path -eq $root) { $window.Quit() }
    if ($decoy -and [IO.Directory]::Exists($decoy)) { [IO.Directory]::Delete($decoy, $true) }
    if ($root -and [IO.Directory]::Exists($root)) { [IO.Directory]::Delete($root, $true) }
}
if ($passed) { Record-Drag 'PASS complete drag' } else { exit 1 }
