<#
.SYNOPSIS
  Installs, updates and removes lince for real and checks the result.

.DESCRIPTION
  For throwaway machines only (GitHub's runners): it needs administrator
  rights, installs lince and deletes its settings. Each scenario starts from a
  machine without lince and stops at the first failure.

  Screenshots and installer logs go to -Output.
#>
param(
    [Parameter(Mandatory)][ValidateSet('fresh', 'upgrade', 'download', 'wizard')][string]$Scenario,
    # Folder build.ps1 wrote, and another one with a higher version (upgrade).
    [string]$Package = 'package',
    [string]$NextPackage = 'package-next',
    # A lince.exe of an earlier version (upgrade).
    [string]$OldExe = 'old/lince.exe',
    [string]$Output = 'test-output'
)
$ErrorActionPreference = 'Stop'
if (-not $env:CI) { throw 'This changes the machine it runs on; only for CI.' }

$Output = (New-Item -ItemType Directory -Force $Output).FullName
$Package = (Resolve-Path $Package).Path
$app = "$env:ProgramFiles\lince"
$exe = "$app\lince.exe"
$settings = "$env:APPDATA\lince"
$state = "$env:LOCALAPPDATA\lince"
$shortcut = "$env:ProgramData\Microsoft\Windows\Start Menu\Programs\lince.lnk"
$uninstallKey = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\{7C0B7E0E-3D0C-4C57-9E0B-5B8B2C6E41D7}_is1'

Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class Native {
    [DllImport("user32.dll")] public static extern IntPtr GetShellWindow();
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindow(string type, string title);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr window, uint message, IntPtr wparam, IntPtr lparam);
    [DllImport("ntdll.dll")] public static extern int NtSuspendProcess(IntPtr process);
    [DllImport("advapi32.dll", SetLastError = true)]
    static extern bool OpenProcessToken(IntPtr process, uint access, out IntPtr token);
    [DllImport("advapi32.dll", SetLastError = true)]
    static extern bool GetTokenInformation(IntPtr token, int kind, out int value, int size, out int needed);
    public static bool Elevated(IntPtr process) {
        IntPtr token; int value, needed;
        if (!OpenProcessToken(process, 8, out token)) throw new System.ComponentModel.Win32Exception();
        if (!GetTokenInformation(token, 20, out value, 4, out needed)) throw new System.ComponentModel.Win32Exception();
        return value != 0;
    }
}
'@

function Check([string]$what, [bool]$ok) {
    if (-not $ok) { Screenshot 'failure'; throw "FAILED: $what" }
    Write-Host "ok   $what"
}
function WaitFor([scriptblock]$condition, [int]$seconds = 20) {
    $end = (Get-Date).AddSeconds($seconds)
    while ((Get-Date) -lt $end) {
        if (& $condition) { return $true }
        Start-Sleep -Milliseconds 200
    }
    return $false
}
function Screenshot([string]$name) {
    $area = [Windows.Forms.SystemInformation]::VirtualScreen
    $image = [Drawing.Bitmap]::new($area.Width, $area.Height)
    $canvas = [Drawing.Graphics]::FromImage($image)
    try { $canvas.CopyFromScreen($area.Location, [Drawing.Point]::Empty, $area.Size) } catch { Write-Host "no screenshot: $_" }
    $image.Save("$Output\$name.png")
    $canvas.Dispose(); $image.Dispose()
}
function Keys([string]$keys) { [Windows.Forms.SendKeys]::SendWait($keys) }
function Lince { @(Get-Process lince -ErrorAction SilentlyContinue | Where-Object Path -eq $exe) }
function LinceId { $p = Lince; if ($p.Count -eq 1) { $p[0].Id } }
function Task { Get-ScheduledTask lince -ErrorAction SilentlyContinue }
function Hash($path) { (Get-FileHash $path).Hash }
function InstallerIn($folder) { (Get-ChildItem "$folder\lince-*-setup.exe").FullName }

# Not Start-Process -Wait: it would also wait for the lince they open.
function RunAndWait($file, [string[]]$arguments, [int]$seconds = 120) {
    $p = Start-Process $file -ArgumentList $arguments -PassThru
    $null = $p.Handle
    if (-not $p.WaitForExit($seconds * 1000)) { Check "$file ends within $seconds s" $false }
    $p.ExitCode
}
function Install($setup, [string]$log, [string[]]$more = @()) {
    $code = RunAndWait $setup (@('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', "/LOG=$Output\$log.log") + $more)
    Check "installer exits with 0 ($log)" ($code -eq 0)
}
function Uninstall([string]$log, [string[]]$more = @()) {
    $code = RunAndWait "$app\unins000.exe" (@('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', "/LOG=$Output\$log.log") + $more)
    Check "uninstaller exits with 0 ($log)" ($code -eq 0)
}
# The desktop of the runner is elevated, unlike on a normal PC. A new logon of
# the same user gets the usual filtered token, so start Explorer again with
# one. Returns whether that worked; if not, the elevated desktop comes back.
function UseNormalDesktop {
    $policies = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System'
    Set-ItemProperty $policies FilterAdministratorToken 1
    Set-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon' AutoRestartShell 0
    # Throwaway machine, throwaway password.
    $password = ConvertTo-SecureString "Aa1!$([guid]::NewGuid())" -AsPlainText -Force
    Set-LocalUser $env:USERNAME -Password $password
    $user = [pscredential]::new("$env:COMPUTERNAME\$env:USERNAME", $password)
    Get-Process explorer | Stop-Process -Force
    [void](WaitFor { -not (Get-Process explorer -ErrorAction SilentlyContinue) })
    try { Start-Process "$env:SystemRoot\explorer.exe" -Credential $user -WorkingDirectory $env:SystemRoot } catch { Write-Host "explorer: $_" }
    Start-Sleep 5
    $explorer = Get-Process explorer -ErrorAction SilentlyContinue | Select-Object -First 1
    Screenshot 'desktop'
    if ($explorer -and [Native]::GetShellWindow() -ne [IntPtr]::Zero) {
        $elevated = [Native]::Elevated($explorer.Handle)
        Write-Host "explorer $($explorer.Id) elevated: $elevated"
        return -not $elevated
    }
    Write-Host 'explorer did not stay open'
    Start-Process "$env:SystemRoot\explorer.exe"
    Start-Sleep 5
    return $false
}
function LogSays([string]$log, [string]$text) { [bool](Select-String -Path "$Output\$log.log" -SimpleMatch $text -Quiet) }

function CheckInstalled([bool]$autostart = $true) {
    Check 'lince runs from Program Files' (WaitFor { (Lince).Count -eq 1 })
    Check 'it runs elevated (it reads the NTFS index)' ([Native]::Elevated((Lince)[0].Handle))
    Check 'it is in the Start menu' (Test-Path $shortcut)
    Check 'licenses are installed' ((Test-Path "$app\LICENSE.txt") -and (Test-Path "$app\THIRD-PARTY-LICENSES.txt"))
    Check 'it is listed in installed apps' (Test-Path $uninstallKey)
    if ($autostart) {
        $task = Task
        Check 'the logon task exists' ($null -ne $task)
        Check 'the task starts the installed copy' ($task.Actions[0].Execute -eq $exe)
        Check 'the task runs elevated' ($task.Principal.RunLevel -eq 'Highest')
    } else {
        Check 'there is no logon task' ($null -eq (Task))
    }
}
function CheckRemoved {
    Check 'lince does not run' ((Lince).Count -eq 0)
    Check 'the folder is gone' (WaitFor { -not (Test-Path $app) })
    Check 'the logon task is gone' ($null -eq (Task))
    Check 'the Start menu entry is gone' (-not (Test-Path $shortcut))
    Check 'it is no longer listed in installed apps' (-not (Test-Path $uninstallKey))
}

Check 'the machine starts without lince' (-not (Test-Path $app) -and -not (Task))
$setup = InstallerIn $Package

switch ($Scenario) {
    'fresh' {
        # Opened later through lince: writes down which rights it got.
        $report = "$env:PUBLIC\lince-rights.txt"
        $link = (New-Object -ComObject WScript.Shell).CreateShortcut("$env:ProgramData\Microsoft\Windows\Start Menu\Programs\zzrights.lnk")
        $link.TargetPath = "$env:SystemRoot\System32\cmd.exe"
        $link.Arguments = "/c whoami /groups > `"$report`""
        $link.Save()

        $normalDesktop = UseNormalDesktop
        Install $setup 'fresh-install'
        CheckInstalled
        Check 'settings were created' (WaitFor { Test-Path "$settings\config.toml" })
        Check 'the file index is built and saved' (WaitFor { Test-Path "$state\cache\files-C.idx" } 60)

        Start-Process $exe '--toggle'
        Start-Sleep 2
        Screenshot 'fresh-launcher'
        Keys 'zzrights'
        Start-Sleep 2
        Screenshot 'fresh-search'
        Keys '{ENTER}'
        Check 'lince opened the result' (WaitFor { (Test-Path $report) -and (Get-Item $report).Length -gt 0 })
        Start-Sleep 1
        $notElevated = (Get-Content $report -Raw) -match 'S-1-16-8192'

        Write-Host "private memory: $([math]::Round((Lince)[0].PrivateMemorySize64 / 1MB, 1)) MB"
        Stop-Process -Id (LinceId) -Force
        Check 'lince can be stopped' (WaitFor { (Lince).Count -eq 0 })
        Start-ScheduledTask lince
        Check 'the logon task starts it again' (WaitFor { (Lince).Count -eq 1 })
        Check 'elevated too' ([Native]::Elevated((Lince)[0].Handle))
        Start-Sleep 2

        Uninstall 'fresh-uninstall'
        Check 'lince was closed in order' (LogSays 'fresh-uninstall' 'lince closed in order.')
        CheckRemoved
        Check 'settings are kept by default' (Test-Path "$settings\config.toml")

        Install $setup 'fresh-no-autostart' '/MERGETASKS="!autostart"'
        CheckInstalled $false
        Uninstall 'fresh-uninstall-all' '/DELETEDATA'
        CheckRemoved
        Check 'settings are deleted when asked' (-not (Test-Path $settings))
        Check 'history and caches are deleted when asked' (-not (Test-Path $state))

        # Last, so that a runner that cannot do this still checks the rest.
        Check 'the desktop was not elevated, as on a normal PC' $normalDesktop
        Check 'what lince opened was not elevated' $notElevated
    }

    'upgrade' {
        # What the README of 0.1 said to do: copy the exe, then turn autostart on.
        New-Item -ItemType Directory $app | Out-Null
        Copy-Item $OldExe $exe
        Check 'the old copy registers its logon task' ((RunAndWait $exe '--install-autostart') -eq 0)
        Start-ScheduledTask lince
        Check 'the old copy runs' (WaitFor { (Lince).Count -eq 1 })
        Check 'it has settings and an index' (WaitFor { (Test-Path "$settings\config.toml") -and (Test-Path "$state\cache\files-C.idx") } 60)
        Add-Content "$settings\config.toml" "`n# mine"
        $old = LinceId

        Install $setup 'upgrade-over-copy'
        Check 'the old one was closed in order' (LogSays 'upgrade-over-copy' 'lince closed in order.')
        CheckInstalled
        Check 'it is a new process' ((LinceId) -ne $old)
        Check 'lince.exe was replaced' ((Hash $exe) -ne (Hash $OldExe))
        Check 'settings are kept' (Select-String "$settings\config.toml" -Pattern '# mine' -Quiet)

        $old = LinceId
        $next = InstallerIn $NextPackage
        Start-Sleep 2
        Install $next 'upgrade-next'
        Check 'the running one was closed in order' (LogSays 'upgrade-next' 'lince closed in order.')
        CheckInstalled
        Check 'it is a new process' ((LinceId) -ne $old)
        Check 'the new version is listed, once' ((Get-ItemProperty $uninstallKey).DisplayVersion -eq [regex]::Match($next, 'lince-(.+)-setup').Groups[1].Value)

        # Autostart turned off by the user stays off; a hung lince is ended.
        Check 'autostart can be turned off' ((RunAndWait $exe '--uninstall-autostart') -eq 0)
        $frozen = (Lince)[0]
        [void][Native]::NtSuspendProcess($frozen.Handle)
        Install $next 'upgrade-frozen'
        Check 'the hung lince was ended' (LogSays 'upgrade-frozen' 'lince did not answer; ending it.')
        CheckInstalled $false
        Check 'it is a new process' ((LinceId) -ne $frozen.Id)

        Uninstall 'upgrade-uninstall'
        CheckRemoved
    }

    'download' {
        $web = Start-Process python -ArgumentList '-m', 'http.server', '8123', '--bind', '127.0.0.1', '--directory', "`"$Package`"" -PassThru -WindowStyle Hidden
        $url = 'http://127.0.0.1:8123'
        $official = 'https://github.com/crizcar/lince/releases/latest/download'
        try {
            Check 'the test server answers' (WaitFor { try { Invoke-WebRequest "$url/install.ps1" | Out-Null; $true } catch { $false } })
            # As users run it, but pointed at the test server.
            $command = "iex ((irm $url/install.ps1).Replace('$official', '$url'))"

            $good = Get-Content "$Package\SHA256SUMS-windows" -Raw
            [IO.File]::WriteAllText("$Package\SHA256SUMS", ($good -replace '(?m)^[0-9a-f]{8}', '00000000'))
            powershell.exe -NoProfile -ExecutionPolicy Bypass -Command $command 2>&1 | Out-String | Write-Host
            Check 'a wrong hash is an error' ($LASTEXITCODE -ne 0)
            Check 'and installs nothing' (-not (Test-Path $app))

            [IO.File]::WriteAllText("$Package\SHA256SUMS", $good)
            powershell.exe -NoProfile -ExecutionPolicy Bypass -Command $command 2>&1 | Out-String | Write-Host
            Check 'install.ps1 works in Windows PowerShell 5.1' ($LASTEXITCODE -eq 0)
            CheckInstalled
            Check 'it leaves no download behind' (-not (Get-ChildItem $env:TEMP -Directory -Filter 'lince-*'))
            Uninstall 'download-uninstall' '/DELETEDATA'
            CheckRemoved

            winget --version
            winget validate --manifest "$Package\winget"
            Check 'winget accepts the manifests' ($LASTEXITCODE -eq 0)
            $local = (New-Item -ItemType Directory "$env:TEMP\winget-test").FullName
            foreach ($file in Get-ChildItem "$Package\winget") {
                (Get-Content $file -Raw) -replace 'https://github.com/crizcar/lince/releases/download/v[0-9.]+', $url | Set-Content "$local\$($file.Name)"
            }
            winget settings --enable LocalManifestFiles
            # The installer is not signed, so SmartScreen stops it with a window
            # nobody can answer here. Off on this throwaway machine only.
            Set-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer' SmartScreenEnabled Off
            $env:SEE_MASK_NOZONECHECKS = '1' # nor the "unknown publisher" one
            $code = RunAndWait winget @('install', '--manifest', "`"$local`"", '--silent', '--accept-package-agreements', '--accept-source-agreements', '--disable-interactivity')
            Check 'winget installs it' ($code -eq 0)
            CheckInstalled
            $code = RunAndWait winget @('uninstall', '--manifest', "`"$local`"", '--silent', '--disable-interactivity')
            Check 'winget uninstalls it' ($code -eq 0)
            CheckRemoved
        } finally {
            Stop-Process -Id $web.Id -ErrorAction SilentlyContinue
            Copy-Item "$env:LOCALAPPDATA\Packages\Microsoft.DesktopAppInstaller_8wekyb3d8bbwe\LocalState\DiagOutputDir\*" $Output -ErrorAction SilentlyContinue
        }
    }

    'wizard' {
        # Cancel in English, then the whole way in Spanish, by keyboard.
        $p = Start-Process $setup -ArgumentList '/LANG=en' -PassThru
        Start-Sleep 5
        Screenshot 'wizard-en-1-options'
        Keys '{ESC}'
        Start-Sleep 1
        Keys '{LEFT}{ENTER}'
        Check 'the wizard can be cancelled' ($p.WaitForExit(10000))
        Check 'and installs nothing' (-not (Test-Path $app))

        $p = Start-Process $setup -ArgumentList '/LANG=es', "/LOG=$Output\wizard-install.log" -PassThru
        Start-Sleep 5
        Screenshot 'wizard-es-1-options'
        Keys '{ENTER}'
        Check 'the files are installed' (WaitFor { (Test-Path $uninstallKey) -and (Task) } 60)
        Start-Sleep 3
        Screenshot 'wizard-es-2-finished'
        Keys '{ENTER}'
        Check 'the wizard ends' ($p.WaitForExit(10000))
        CheckInstalled
        Start-Sleep 3
        Screenshot 'wizard-es-3-lince-open'
        Keys '{ESC}'

        $p = Start-Process "$app\unins000.exe" -ArgumentList "/LOG=$Output\wizard-uninstall.log" -PassThru
        Start-Sleep 3
        Screenshot 'wizard-es-4-uninstall'
        Keys '{LEFT}{ENTER}'
        Start-Sleep 3
        Screenshot 'wizard-es-5-delete-data'
        # On top but without the focus, so by the button and not by keyboard.
        $question = [Native]::FindWindow('#32770', 'Desinstalar')
        Check 'it asks about the settings' ($question -ne [IntPtr]::Zero)
        [void][Native]::PostMessage($question, 0x0111, [IntPtr]6, [IntPtr]::Zero) # WM_COMMAND, IDYES
        Check 'lince is removed' (WaitFor { -not (Test-Path $exe) } 30)
        Start-Sleep 2
        Screenshot 'wizard-es-6-removed'
        $done = [Native]::FindWindow('#32770', 'Desinstalar - lince')
        [void][Native]::PostMessage($done, 0x0111, [IntPtr]1, [IntPtr]::Zero) # IDOK
        CheckRemoved
        Check 'settings are deleted when asked' (-not (Test-Path $settings) -and -not (Test-Path $state))
    }
}
Write-Host "`n$Scenario`: everything passed"
