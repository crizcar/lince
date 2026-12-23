# Opening a result must be remembered in usage.toml.
# -PlainDesktop: with Explorer running without administrator rights, as on any
# computer where lince is the only elevated one: whose are the files it writes?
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
  # The runner's account always has administrator rights, so the desktop is
  # another user's, and lince's files are in a folder of that user.
  $password = ConvertTo-SecureString "Aa1!$([guid]::NewGuid())" -AsPlainText -Force
  $null = New-LocalUser plain -Password $password
  Add-LocalGroupMember Users plain -ErrorAction SilentlyContinue
  $null = New-Item -ItemType Directory C:\plain\Roaming, C:\plain\Local
  icacls C:\plain /grant 'plain:(OI)(CI)F' /T | Out-Null
  $env:APPDATA = 'C:\plain\Roaming'; $env:LOCALAPPDATA = 'C:\plain\Local'
  $usage = 'C:\plain\Local\lince\usage.toml'
  $cred = New-Object pscredential 'plain', $password
  Start-Process "$env:SystemRoot\explorer.exe" -Credential $cred -WorkingDirectory C:\ -LoadUserProfile
  $up = Until 60 { [W]::GetShellWindow() -ne [IntPtr]::Zero }
  Get-CimInstance Win32_Process -Filter "name='explorer.exe'" | ForEach-Object { Write-Host "explorer $($_.ProcessId): $((Invoke-CimMethod -InputObject $_ -MethodName GetOwner).User)" }
  Shot '00-plain-desktop'
  Check 'a plain desktop started' $up
  if (-not $up) { Finish }
  Start-Sleep 5
}
$doc = Join-Path $(if ($PlainDesktop) { 'C:\plain' } else { [Environment]::GetFolderPath('MyDocuments') }) 'zzlinceprobe.txt'
Set-Content $doc 'probe'
Shot '00-desktop'
$p = Start-Lince
Start-Sleep 1
$explorer = 0; $null = [W]::GetWindowThreadProcessId([W]::GetShellWindow(), [ref]$explorer)
Write-Host "lince: $([Integrity]::Of($p.Id)); desktop: $([Integrity]::Of($explorer))"
Check 'index saved' (Until 60 { Test-Path (Join-Path $env:LOCALAPPDATA 'lince\cache\files-C.idx') })
Start-Sleep 5
Mem $p 'started'
Shot '01-started'
# The first run shows itself.
Check 'the welcome shows by itself' (Until 5 { Launcher-Visible })
Key 0x1B; Start-Sleep 1
Key 0x12, 0x20   # Alt+Space
Check 'Alt+Space shows the launcher' (Until 5 { Launcher-Visible })
Start-Sleep 1; Shot '02-open'
if ($PlainDesktop) {
  # This desktop has no taskbar and opens nothing, so stop here: what counts is
  # who writes the files, the settings at the start and the history at the end.
  # With administrator rights they would belong to Administrators.
  $null = [W]::PostMessageW((Find-Window 'lince.main.8d2f6c41'), 0x10, 0, 0)
  Check 'it exits' $p.WaitForExit(15000)
  foreach ($f in (Join-Path $env:APPDATA 'lince\config.toml'), $usage) {
    $owner = if (Test-Path $f) { (Get-Acl $f).Owner } else { 'missing' }
    Write-Host "$f : $owner"
    Check "$(Split-Path $f -Leaf) written as the plain user" ($owner -match '\\plain$')
  }
  Finish
  exit 0
}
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
