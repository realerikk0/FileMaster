# Install the verified portable build for the current Windows user.
[CmdletBinding()]
param(
    [string]$SourcePath
)

$ErrorActionPreference = 'Stop'
$installDir = Join-Path $env:LOCALAPPDATA 'Programs\FileMaster'
$exePath = Join-Path $installDir 'FileMaster.exe'

try {
    # Resolve the default in the script body; Windows PowerShell can evaluate
    # parameter defaults before PSScriptRoot has been populated.
    if ([string]::IsNullOrWhiteSpace($SourcePath)) {
        $SourcePath = Join-Path $PSScriptRoot 'FileMaster.exe'
    }
    $source = (Resolve-Path -LiteralPath $SourcePath).Path
    if ([System.IO.Path]::GetFileName($source) -ine 'FileMaster.exe') {
        throw 'Select FileMaster.exe from the portable directory of a built release.'
    }
    $sourceDir = Split-Path -Parent $source
    $manifestPath = Join-Path (Split-Path -Parent $sourceDir) 'build-manifest.json'
    $manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
    if ($manifest.platform -ne 'windows' -or $manifest.target -ne 'x86_64-pc-windows-msvc') {
        throw 'The release manifest is not for Windows x64.'
    }
    $programs = foreach ($name in @('filemaster-mcp.exe', 'FileMaster.exe')) {
        $entry = @($manifest.entries | Where-Object { $_.relativePath -ceq "portable/$name" })
        if ($entry.Count -ne 1 -or $entry[0].sha256 -notmatch '^[0-9a-fA-F]{64}$') {
            throw "No valid checksum for $name in the release manifest."
        }
        $file = Join-Path $sourceDir $name
        $destination = Join-Path $installDir $name
        $expectedHash = $entry[0].sha256
        if ((Get-Item -LiteralPath $file).Length -ne $entry[0].bytes -or
            (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash -ne $expectedHash) {
            throw "Source SHA-256 or size mismatch for $name. No installation changes were made."
        }
        if ((Test-Path -LiteralPath $destination) -and
            (Get-FileHash -LiteralPath $destination -Algorithm SHA256).Hash -ne $expectedHash) {
            throw "A different $name already exists at $destination. It has been preserved."
        }
        [PSCustomObject]@{ Source = $file; Destination = $destination; Hash = $expectedHash }
    }

    $runtimeKeys = @(
        'HKLM:\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\*',
        'HKLM:\SOFTWARE\Microsoft\EdgeUpdate\Clients\*',
        'HKCU:\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\*',
        'HKCU:\SOFTWARE\Microsoft\EdgeUpdate\Clients\*'
    )
    $runtimes = @($runtimeKeys | ForEach-Object {
        Get-ItemProperty -Path $_ -ErrorAction SilentlyContinue
    } | Where-Object {
        $_.name -like '*WebView2*' -and $_.pv -and $_.pv -ne '0.0.0.0'
    })
    if ($runtimes.Count -eq 0) {
        throw 'Microsoft WebView2 Runtime was not detected. Install the Evergreen Runtime from Microsoft, then run this installer again. No security or firewall settings were changed.'
    }

    $shortcutPath = Join-Path ([Environment]::GetFolderPath('Desktop')) 'FileMaster.lnk'
    $shell = New-Object -ComObject WScript.Shell
    $shortcut = $shell.CreateShortcut($shortcutPath)
    if ((Test-Path -LiteralPath $shortcutPath) -and $shortcut.TargetPath -ine $exePath) {
        throw "The existing shortcut targets another program and has been preserved: $shortcutPath"
    }

    New-Item -ItemType Directory -Path $installDir -Force | Out-Null
    foreach ($program in $programs) {
        if (-not (Test-Path -LiteralPath $program.Destination)) {
            # Never overwrite an existing program, including a concurrent installation.
            [System.IO.File]::Copy($program.Source, $program.Destination, $false)
        }
        if ((Get-FileHash -LiteralPath $program.Destination -Algorithm SHA256).Hash -ne $program.Hash) {
            throw "Installed SHA-256 mismatch at $($program.Destination). The application was not started."
        }
    }
    $installedHash = (Get-FileHash -LiteralPath $exePath -Algorithm SHA256).Hash

    $shortcut.TargetPath = $exePath
    $shortcut.WorkingDirectory = $installDir
    $shortcut.Description = 'FileMaster LAN file transfer'
    $shortcut.Save()

    $appProcess = Get-Process -Name FileMaster -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -ieq $exePath } | Select-Object -First 1
    if (-not $appProcess) {
        $appProcess = Start-Process -FilePath $exePath -WorkingDirectory $installDir -PassThru
    }

    Write-Host "Version: $([Diagnostics.FileVersionInfo]::GetVersionInfo($exePath).ProductVersion)"
    Write-Host "Build: $($manifest.build)"
    Write-Host "Path: $exePath"
    Write-Host "Bytes: $((Get-Item -LiteralPath $exePath).Length)"
    Write-Host "SHA256: $($installedHash.ToLowerInvariant())"
    Write-Host "Shortcut: $shortcutPath"
    Write-Host "WebView2: $(($runtimes | ForEach-Object { $_.pv } | Sort-Object -Unique) -join ', ')"
    Write-Host "Process ID: $($appProcess.Id)"

    $listeners = @()
    $canInspectPorts = [bool](Get-Command Get-NetTCPConnection -ErrorAction SilentlyContinue)
    for ($attempt = 0; $attempt -lt 15; $attempt++) {
        Start-Sleep -Seconds 1
        $appProcess.Refresh()
        if ($appProcess.HasExited) {
            throw 'FileMaster exited after launch. Check the visible application error before retrying.'
        }
        if ($canInspectPorts) {
            $listeners = @(Get-NetTCPConnection -State Listen -OwningProcess $appProcess.Id -ErrorAction SilentlyContinue)
            if ($listeners.Count -gt 0) { break }
        } elseif ($appProcess.MainWindowHandle -ne 0) {
            break
        }
    }
    if (Get-Command Get-NetIPAddress -ErrorAction SilentlyContinue) {
        Write-Host 'Local IPv4 addresses:'
        Get-NetIPAddress -AddressFamily IPv4 -ErrorAction SilentlyContinue |
            Where-Object { $_.IPAddress -notlike '127.*' } |
            Select-Object InterfaceAlias, IPAddress | Format-Table -AutoSize | Out-Host
    }
    if ($listeners.Count -gt 0) {
        Write-Host 'Application TCP listeners:'
        $listeners | Select-Object LocalAddress, LocalPort, OwningProcess |
            Format-Table -AutoSize | Out-Host
    } else {
        Write-Warning 'TCP listening could not be confirmed. Default port is 39871; check the application window for listener or network errors.'
    }
    Write-Host 'Installed and process running. Confirm the native window, device pairing and file transfer separately.'
    Write-Host 'Existing application data, auto-start, security settings and firewall rules were not changed.'
    exit 0
} catch {
    Write-Host "Installation/verification stopped: $($_.Exception.Message)" -ForegroundColor Red
    exit 1
}
