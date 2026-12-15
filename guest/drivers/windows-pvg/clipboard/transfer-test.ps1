# Usage: powershell.exe -STA -File transfer-test.ps1 in a disposable Windows guest.
# SPDX-License-Identifier: GPL-2.0-or-later
# Put the install stick's combined guesthouse-clipboard.cs next to this file.
# Run the ignored windows_transfer test on the Mac with the clone's private socket.
$ErrorActionPreference = 'Stop'
$log = Join-Path $PSScriptRoot 'RESULT.LOG'
$program = Join-Path $env:TEMP 'guesthouse-transfer-test.exe'
try {
    Add-Type -AssemblyName System.Windows.Forms,System.Drawing
    $src = [IO.File]::ReadAllText((Join-Path $PSScriptRoot 'guesthouse-clipboard.cs'))
    Add-Type -TypeDefinition $src -ReferencedAssemblies System.Windows.Forms,System.Drawing,System.Web.Extensions.dll,System.Core.dll,Microsoft.CSharp.dll -OutputAssembly $program -OutputType WindowsApplication -IgnoreWarnings
    Add-Content $log 'C# compile OK'
    Add-Type -ReferencedAssemblies System.Windows.Forms,System.Drawing -TypeDefinition @'
using System;
using System.IO;
using System.Drawing;
using System.Windows.Forms;
using System.Runtime.InteropServices;
public class TransferProbe : NativeWindow {
    [DllImport("user32.dll")] static extern bool AddClipboardFormatListener(IntPtr window);
    string log;
    int step = -1;
    public TransferProbe(string path) {
        log = path;
        CreateHandle(new CreateParams { Parent = new IntPtr(-3) });
        if (!AddClipboardFormatListener(Handle)) throw new Exception("listener");
    }
    protected override void WndProc(ref Message m) {
        if (m.Msg == 0x31d) {
            try { Check(); }
            catch (Exception ex) { File.AppendAllText(log, ex.ToString()); Application.ExitThread(); }
        }
        base.WndProc(ref m);
    }
    void Check() {
        if (step == -1 && Clipboard.ContainsText()) {
            if (Clipboard.GetText() != "Mac\r\nclipboard") throw new Exception("text or line endings");
            step++;
            File.AppendAllText(log, "Mac text OK\r\n");
            Clipboard.SetText("Guest\r\nclipboard");
        } else if (step == 0 && Clipboard.ContainsImage()) {
            using (Image img = Clipboard.GetImage()) {
                if (img.Width != 31 || img.Height != 23) throw new Exception("PNG size");
                using (var b = new Bitmap(img))
                    if (b.GetPixel(10,11).R != 123) throw new Exception("wrong pixel");
            }
            step++;
            File.AppendAllText(log, "Mac PNG pixels OK\r\n");
            using (var b = new Bitmap(17,11)) {
                b.SetPixel(3,5,Color.Blue);
                Clipboard.SetImage(b);
            }
        } else if (step == 1 && Clipboard.ContainsFileDropList()) {
            string root = Clipboard.GetFileDropList()[0];
            byte[] data = File.ReadAllBytes(Path.Combine(root,"probe.bin"));
            if (data.Length != 1048576 || !Directory.Exists(Path.Combine(root,"empty"))) throw new Exception("tree");
            for (int i=0; i<data.Length; i++) if (data[i] != i%251) throw new Exception("file content");
            string reply = Path.Combine(Path.GetTempPath(),Guid.NewGuid().ToString("N"));
            Directory.CreateDirectory(Path.Combine(reply,"empty"));
            File.WriteAllBytes(Path.Combine(reply,"return.bin"),data);
            step++;
            File.AppendAllText(log, "Mac file and empty folder OK\r\n");
            Clipboard.SetFileDropList(new System.Collections.Specialized.StringCollection {reply});
        } else if (step == 2 && Clipboard.ContainsText(TextDataFormat.Rtf)) {
            if (Clipboard.GetText() != "Mac" || !Clipboard.GetText(TextDataFormat.Rtf).Contains(@"\b Mac")) throw new Exception("RTF");
            step++;
            var data = new DataObject();
            data.SetText("Guest",TextDataFormat.UnicodeText);
            data.SetText(@"{\rtf1\ansi\i Guest}",TextDataFormat.Rtf);
            Clipboard.SetDataObject(data,true);
            File.AppendAllText(log, "Mac RTF OK\r\nPASS complete transfer\r\n");
            Application.ExitThread();
        }
    }
}
'@
    $probe = New-Object TransferProbe $log
    $timer = New-Object Windows.Forms.Timer
    $timer.Interval = 45000
    $timer.add_Tick({ [Windows.Forms.Application]::ExitThread() })
    $timer.Start()
    $proc = Start-Process $program -PassThru
    [Windows.Forms.Application]::Run()
    [GC]::KeepAlive($probe)
    Start-Sleep -Seconds 2
} catch { Add-Content $log ($_ | Out-String) }
finally { if ($proc -and !$proc.HasExited) { $proc.Kill() } }
