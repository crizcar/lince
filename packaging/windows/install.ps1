# Installs the latest lince for Windows:
#
#   irm https://github.com/crizcar/lince/releases/latest/download/install.ps1 | iex
#
# Downloads the installer of the latest release, checks it against the
# published SHA256SUMS and runs it. Works in Windows PowerShell 5.1 and later.
# Keep this file ASCII: 5.1 does not read a downloaded script as UTF-8.
param(
    [string]$BaseUrl = 'https://github.com/crizcar/lince/releases/latest/download'
)

# In a child scope, so that `iex` leaves the caller's preferences alone.
& {
    param([string]$BaseUrl)
    $ErrorActionPreference = 'Stop'
    # The progress bar of 5.1 makes downloads many times slower.
    $ProgressPreference = 'SilentlyContinue'
    [Net.ServicePointManager]::SecurityProtocol =
        [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

    $es = (Get-UICulture).TwoLetterISOLanguageName -eq 'es'
    $o = [char]0xF3 # o with an acute accent
    function Say($english, $spanish) { if ($es) { $spanish } else { $english } }

    if (-not [Environment]::Is64BitOperatingSystem -or [Environment]::OSVersion.Version.Major -lt 10) {
        throw (Say 'lince needs 64-bit Windows 10 or 11.' 'lince necesita Windows 10 u 11 de 64 bits.')
    }

    $dir = Join-Path ([IO.Path]::GetTempPath()) ('lince-' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory $dir | Out-Null
    $lock = $null
    try {
        $sums = Join-Path $dir 'SHA256SUMS'
        Invoke-WebRequest "$BaseUrl/SHA256SUMS" -OutFile $sums -UseBasicParsing
        $found = @(Get-Content $sums | ForEach-Object {
            if ($_ -match '^([0-9a-fA-F]{64}) [ *](lince-[0-9A-Za-z.-]+-setup\.exe)$') {
                [pscustomobject]@{ Hash = $Matches[1]; Name = $Matches[2] }
            }
        })
        if ($found.Count -ne 1) {
            throw (Say 'The latest release has no Windows installer.' 'No hay un instalador de Windows publicado.')
        }
        $name = $found[0].Name
        Write-Host (Say "Downloading $name..." "Descargando $name...")
        $setup = Join-Path $dir $name
        Invoke-WebRequest "$BaseUrl/$name" -OutFile $setup -UseBasicParsing

        # Stays open until the installer ends: nobody can swap the file between
        # the check and the moment it runs with administrator rights.
        $lock = [IO.File]::Open($setup, 'Open', 'Read', 'Read')
        $actual = (Get-FileHash -InputStream $lock -Algorithm SHA256).Hash
        if ($actual -ne $found[0].Hash) {
            throw (Say 'The download is damaged (wrong SHA-256). Nothing was installed; try again.' `
                "La descarga no coincide con el original (SHA-256). No se instal$o nada; prueba otra vez.")
        }

        Write-Host (Say 'Installing. Windows will ask for permission...' 'Instalando. Windows va a pedir permiso...')
        try {
            $run = Start-Process $setup -ArgumentList '/SILENT', '/NORESTART' -Verb RunAs -PassThru
                # Not -Wait: that also waits for lince, which the installer opens.
                $run.WaitForExit()
        } catch {
            throw (Say 'Not installed: permission was not given.' "No se instal${o}: falt$o dar permiso.")
        }
        if ($run.ExitCode -ne 0) {
            throw (Say "The installer failed (code $($run.ExitCode))." "El instalador fall$o (c${o}digo $($run.ExitCode)).")
        }
        Write-Host (Say 'Done. Press Alt+Space to open lince.' 'Listo. Presiona Alt+Espacio para abrir lince.')
    } finally {
        if ($lock) { $lock.Dispose() }
        Remove-Item $dir -Recurse -Force -ErrorAction SilentlyContinue
    }
} $BaseUrl
