# Ctrl+M on a web page: is every element labelled, already in the first scan, and does its label click it?
param([Parameter(Mandatory)][ValidateSet('chrome', 'msedge')][string]$Browser)
. $PSScriptRoot/win-common.ps1
$exe = @("$env:ProgramFiles\Google\Chrome\Application\chrome.exe", "${env:ProgramFiles(x86)}\Google\Chrome\Application\chrome.exe",
         "${env:ProgramFiles(x86)}\Microsoft\Edge\Application\msedge.exe", "$env:ProgramFiles\Microsoft\Edge\Application\msedge.exe") |
  Where-Object { $_ -match $Browser -and (Test-Path $_) } | Select-Object -First 1
Write-Host "$exe $((Get-Item $exe).VersionInfo.ProductVersion)"
$page = 'file:///' + ((Resolve-Path "$PSScriptRoot/win-page.html").Path -replace '\\', '/')
function Open-Browser([string]$name, [string[]]$extra) {
  $dir = Join-Path $env:RUNNER_TEMP "$Browser-$name"
  Start-Process $exe (@("--user-data-dir=$dir", '--no-first-run', '--no-default-browser-check', '--window-size=1000,700', '--window-position=0,0') + $extra)
  $ok = Until 40 { (Foreground) -match 'LP' }
  if (-not $ok) { Write-Host "foreground is $(Foreground)" }
  Start-Sleep 3
}
function Close-Browser { Get-Process $Browser -ErrorAction SilentlyContinue | Stop-Process -Force; Start-Sleep 2 }

# 1. Several scans of a browser nobody has asked for its tree yet.
Open-Browser 'cold' @($page)
Write-Host '--- a cold browser, scan after scan'
$counts = @(1..4 | ForEach-Object {
  $o = & target/release/examples/try.exe --once --hold 300 --title LP 2>&1 | Out-String
  Write-Host $o
  if ($o -match '(\d+) elements') { [int]$Matches[1] } else { 0 }
})
Write-Host "COUNTS $($counts -join ' ')"
Check 'the first scan finds as much as the last' ($counts[0] -gt 0 -and $counts[0] -eq $counts[-1])
Shot "$Browser-1-window"
Close-Browser

# 2. The real lince with the real hotkey.
$p = Start-Lince
Start-Sleep 5
Open-Browser 'hotkey' @($page)
Mem $p 'before'
Key 0x11, 0x4D
Start-Sleep -Milliseconds 2500
Shot "$Browser-2-first-ctrl-m"
Key 0x1B
Start-Sleep 1
Key 0x11, 0x4D
Start-Sleep -Milliseconds 2500
Shot "$Browser-3-second-ctrl-m"
Key 0x1B
Close-Browser

# 3. Only the page (kiosk), so every label can be tried in turn.
Open-Browser 'kiosk' @('--kiosk', $page)
foreach ($c in 'asdfghjklqwertyuiop'.ToCharArray()) {
  Key 0x11, 0x4D
  Start-Sleep -Milliseconds 1200
  if ($c -eq 'a') { Shot "$Browser-4-kiosk" }
  Key ([byte][char]::ToUpper($c))
  Start-Sleep -Milliseconds 600
  Write-Host "$c -> $([W]::Text([W]::GetForegroundWindow()))"
  Key 0x1B
  Start-Sleep -Milliseconds 300
}
$title = Foreground
Write-Host "TITLE $title"
Shot "$Browser-5-kiosk-end"
foreach ($n in 'button', 'link', 'input', 'check', 'radio', 'select', 'textarea', 'rolebutton', 'editable', 'tab', 'switch', 'details', 'iframe', 'shadow') {
  Check "$n clicked" ($title -match "\b$n\b")
}
Start-Sleep 40
Mem $p 'idle after use'
Close-Browser
Stop-Process -Id $p.Id -Force
Finish
