# Drives the real lince.exe on a GitHub runner like a user would.
$ErrorActionPreference = 'Stop'
$Out = Join-Path $PWD 'try-out'
New-Item -ItemType Directory -Force $Out | Out-Null
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type @'
using System; using System.Runtime.InteropServices; using System.Text;
public static class W {
  [DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern IntPtr GetShellWindow();
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowW(string c, string t);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowTextW(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetClassNameW(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  public static string Text(IntPtr h) { var s = new StringBuilder(512); GetWindowTextW(h, s, 512); return s.ToString(); }
  public static string Class(IntPtr h) { var s = new StringBuilder(256); GetClassNameW(h, s, 256); return s.ToString(); }
}
'@
function Key([byte[]]$vks) {
  foreach ($k in $vks) { [W]::keybd_event($k, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 20 }
  [array]::Reverse($vks)
  foreach ($k in $vks) { [W]::keybd_event($k, 0, 2, [UIntPtr]::Zero); Start-Sleep -Milliseconds 20 }
}
function Send-Text([string]$s) { [System.Windows.Forms.SendKeys]::SendWait($s); Start-Sleep -Milliseconds 700 }
function Shot([string]$name) {
  $b = [System.Windows.Forms.SystemInformation]::VirtualScreen
  $bmp = New-Object System.Drawing.Bitmap $b.Width, $b.Height
  $g = [System.Drawing.Graphics]::FromImage($bmp)
  $g.CopyFromScreen($b.X, $b.Y, 0, 0, $bmp.Size)
  $bmp.Save((Join-Path $Out "$name.png")); $g.Dispose(); $bmp.Dispose()
}
function Foreground { $h = [W]::GetForegroundWindow(); "[$([W]::Class($h))] $([W]::Text($h))" }
function Until([int]$sec, [scriptblock]$cond) {
  $end = (Get-Date).AddSeconds($sec)
  while ((Get-Date) -lt $end) { if (& $cond) { return $true }; Start-Sleep -Milliseconds 200 }
  return $false
}
$script:Failures = @()
function Check([string]$what, [bool]$ok) {
  if ($ok) { Write-Host "PASS  $what" } else { Write-Host "FAIL  $what"; $script:Failures += $what }
}
function Start-Lince([string[]]$argv) {
  $a = @{ FilePath = (Resolve-Path 'target/release/lince.exe').Path; PassThru = $true
          RedirectStandardError = (Join-Path $Out "lince-$(Get-Random).err") }
  if ($argv) { $a.ArgumentList = $argv }
  Start-Process @a
}
function Mem($p, [string]$when) {
  $p.Refresh(); Write-Host ("MEM   {0}: private {1:n2} MB" -f $when, ($p.PrivateMemorySize64 / 1MB))
}
function Find-Window([string]$class) { [W]::FindWindowW($class, [NullString]::Value) }
function Launcher-Visible { $h = Find-Window 'LinceLauncher'; ($h -ne [IntPtr]::Zero) -and [W]::IsWindowVisible($h) }
function Finish {
  Get-ChildItem $Out -Filter *.err | ForEach-Object { Write-Host "--- $($_.Name)"; Get-Content $_.FullName }
  if ($script:Failures) { Write-Host "$($script:Failures.Count) failed"; exit 1 }
}
Add-Type @'
using System; using System.Runtime.InteropServices;
public static class Integrity {
  [DllImport("kernel32.dll")] static extern IntPtr OpenProcess(uint a, bool i, int pid);
  [DllImport("advapi32.dll")] static extern bool OpenProcessToken(IntPtr p, uint a, out IntPtr t);
  [DllImport("advapi32.dll")] static extern bool GetTokenInformation(IntPtr t, int c, out int v, int n, out int r);
  public static string Of(int pid) {
    IntPtr t; int v, r;
    if (!OpenProcessToken(OpenProcess(0x1000, false, pid), 8, out t)) return "unknown";
    return GetTokenInformation(t, 20, out v, 4, out r) ? (v != 0 ? "elevated" : "not elevated") : "unknown";
  }
}
'@
