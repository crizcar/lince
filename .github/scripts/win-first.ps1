# The first run on a computer where another program already has Alt+Space.
. $PSScriptRoot/win-common.ps1
Add-Type @'
using System; using System.Runtime.InteropServices;
public static class H {
  [DllImport("user32.dll")] public static extern bool RegisterHotKey(IntPtr h, int id, uint mods, uint vk);
}
'@
$config = Join-Path $env:APPDATA 'lince\config.toml'
Check 'no configuration yet' (-not (Test-Path $config))
Check 'Alt+Space taken by this script' ([H]::RegisterHotKey(0, 1, 1, 0x20))
$p = Start-Lince
Check 'the welcome shows by itself' (Until 15 { Launcher-Visible })
Start-Sleep 2; Shot '1-welcome-taken'
Mem $p 'welcome'
$main = Find-Window 'lince.main.8d2f6c41'
# What the shell sends when the balloon is clicked.
$null = [W]::PostMessageW($main, 0x8002, 0, 0x405)
Start-Sleep 2; Shot '2-menu'
# A real click on the balloon would also bring the keyboard; here, use the mouse.
Add-Type @'
using System; using System.Runtime.InteropServices;
public static class M {
  [StructLayout(LayoutKind.Sequential)] public struct R { public int l, t, r, b; }
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out R r);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint f, int x, int y, uint d, UIntPtr e);
}
'@
$r = New-Object M+R
$null = [M]::GetWindowRect((Find-Window '#32768'), [ref]$r)
$line = ($r.b - $r.t) / 11
$null = [M]::SetCursorPos($r.l + 60, $r.t + [int]($line * 2.5))   # third line: Ctrl+Space
Start-Sleep -Milliseconds 300
[M]::mouse_event(2, 0, 0, 0, 0); [M]::mouse_event(4, 0, 0, 0, 0)
Start-Sleep 2; Shot '3-picked'
Get-Content $config
Check 'the new hotkey is saved' ((Get-Content $config -Raw) -match 'launcher = "Ctrl\+Space"')
Key 0x1B; Start-Sleep 1
Check 'hidden' (-not (Launcher-Visible))
Key 0x11, 0x20
Check 'the new hotkey works' (Until 5 { Launcher-Visible })
Start-Sleep 1; Shot '4-welcome-new-hotkey'
Stop-Process -Id $p.Id -Force; Start-Sleep 2

# Later starts are silent, unless something was asked for.
$p = Start-Lince; Start-Sleep 5
Check 'the second start is silent' (-not (Launcher-Visible))
Stop-Process -Id $p.Id -Force; Start-Sleep 2
$p = Start-Lince '--toggle'
Check '--toggle on a new start shows it' (Until 10 { Launcher-Visible })
Stop-Process -Id $p.Id -Force; Start-Sleep 2
Remove-Item $config
$p = Start-Lince '--toggle'
Check '--toggle on the first run shows it' (Until 10 { Launcher-Visible })
Start-Sleep 3
Check 'and it stays' (Launcher-Visible)
Stop-Process -Id $p.Id -Force
Finish
