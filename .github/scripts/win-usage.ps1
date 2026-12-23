# Opening a result must be remembered in usage.toml.
# -PlainDesktop: with Explorer running without administrator rights, as on any
# computer where lince is the only elevated one.
param([switch]$PlainDesktop)
. $PSScriptRoot/win-common.ps1
$usage = Join-Path $env:LOCALAPPDATA 'lince\usage.toml'
$shell = [W]::GetShellWindow()
Write-Host "shell window: $shell  EnableLUA: $((Get-ItemProperty HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System).EnableLUA)"
Get-Process explorer -ErrorAction SilentlyContinue | Format-Table Id, SessionId, StartTime
if ($shell -eq [IntPtr]::Zero) { Start-Process explorer; Start-Sleep 8; Write-Host "shell window now: $([W]::GetShellWindow())" }
if ($PlainDesktop) {
  Set-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon' AutoRestartShell 0
  Get-Process explorer | Stop-Process -Force
  $who = New-ScheduledTaskPrincipal -UserId "$env:USERDOMAIN\$env:USERNAME" -LogonType Interactive -RunLevel Limited
  $null = Register-ScheduledTask 'plain-explorer' -Action (New-ScheduledTaskAction -Execute "$env:SystemRoot\explorer.exe") -Principal $who
  Start-ScheduledTask 'plain-explorer'
  $null = Until 30 { [W]::GetShellWindow() -ne [IntPtr]::Zero }
  Start-Sleep 5
}
$doc = Join-Path ([Environment]::GetFolderPath('MyDocuments')) 'zzlinceprobe.txt'
Set-Content $doc 'probe'
Shot '00-desktop'
$p = Start-Lince
Start-Sleep 1
$explorer = 0; $null = [W]::GetWindowThreadProcessId([W]::GetShellWindow(), [ref]$explorer)
Write-Host "lince: $([Integrity]::Of($p.Id)); desktop: $([Integrity]::Of($explorer))"
Check 'index saved' (Until 180 { Test-Path (Join-Path $env:LOCALAPPDATA 'lince\cache\files-C.idx') })
Start-Sleep 5
Mem $p 'started'
if ($PlainDesktop) { Check 'the desktop is not elevated' ([Integrity]::Of($explorer) -eq 'not elevated') }
Shot '01-started'
# The first run shows itself.
Check 'the welcome shows by itself' (Until 5 { Launcher-Visible })
Key 0x1B; Start-Sleep 1
Key 0x12, 0x20   # Alt+Space
Check 'Alt+Space shows the launcher' (Until 5 { Launcher-Visible })
Start-Sleep 1; Shot '02-open'
Send-Text 'zzlinceprobe'
Start-Sleep 1; Shot '03-file'
Mem $p 'window open'
Send-Text '{ENTER}'
Check 'the file opened' (Until 20 { (Foreground) -match 'zzlinceprobe' })
Write-Host "foreground: $(Foreground)"
Shot '04-file-opened'
Write-Host '--- usage.toml after opening a file'; if (Test-Path $usage) { Get-Content $usage }
Check 'the file is in usage.toml' ((Test-Path $usage) -and ((Get-Content $usage -Raw) -match 'zzlinceprobe'))
Key 0x12, 0x20
$null = Until 5 { Launcher-Visible }
Send-Text 'paint'
Start-Sleep 1; Shot '05-app'
Send-Text '{ENTER}'
Start-Sleep 6; Shot '06-app-opened'
Write-Host '--- usage.toml after opening an app'; if (Test-Path $usage) { Get-Content $usage }
Check 'the app is in usage.toml' ((Test-Path $usage) -and ([regex]::Matches((Get-Content $usage -Raw), 'count').Count -ge 2))
Write-Host "owner of usage.toml: $((Get-Acl $usage).Owner)"
Start-Sleep 40
Mem $p 'idle after use'
$null = [W]::PostMessageW((Find-Window 'lince.main.8d2f6c41'), 0x10, 0, 0)
$gone = $p.WaitForExit(15000)
Write-Host "exited by itself: $gone"
if (-not $gone) { Stop-Process -Id $p.Id -Force }
Get-Content $usage
Finish
