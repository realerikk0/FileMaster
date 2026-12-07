#requires -Version 5.1
<#
.SYNOPSIS
Read local Windows environment metadata for FileMaster acceptance evidence.
.DESCRIPTION
Does not launch FileMaster, read the clipboard/screen/window titles, inject input,
connect remotely, or change system settings. Writes only a new -OutputPath JSON.
Version and SHA256 describe the selected executable, not proof of its source commit.
Use Windows PowerShell 5.1 or later on Windows 11. This script needs no modules.
.EXAMPLE
powershell.exe -NoProfile -File .\Collect-Environment.ps1 -BinaryPath 'C:\Tools\FileMaster.exe' -Role host -OutputPath 'C:\FileMasterTest\windows-environment.json' -NetworkDescription 'Dedicated test LAN' -TargetName 'Notepad' -TargetVersion 'Recorded from About'
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$BinaryPath,
    [Parameter(Mandatory = $true)][ValidateSet('controller', 'host')][string]$Role,
    [Parameter(Mandatory = $true)][string]$OutputPath,
    [string]$NetworkDescription,
    [string]$TargetName,
    [string]$TargetVersion
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ([Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT) { throw 'Run this collector on Windows.' }
foreach ($value in @($BinaryPath, $OutputPath, $NetworkDescription, $TargetName, $TargetVersion)) {
    if ($null -ne $value -and ($value.Length -gt 4096 -or $value.IndexOf([char]0) -ge 0)) { throw 'Argument is too long or contains NUL.' }
}
if ([bool]$TargetName -ne [bool]$TargetVersion) { throw 'TargetName and TargetVersion must be supplied together.' }
foreach ($path in @($BinaryPath, $OutputPath)) {
    # A drive-relative path like C:foo is not an absolute path.
    if ($path -notmatch '^(?:[A-Za-z]:[\\/]|\\\\[^\\]+\\[^\\]+\\)') { throw 'BinaryPath and OutputPath must be absolute paths.' }
}
if (Test-Path -LiteralPath $OutputPath) { throw 'Output already exists; select a new JSON path.' }
if (-not (Test-Path -LiteralPath ([IO.Path]::GetDirectoryName($OutputPath)) -PathType Container)) {
    throw 'Output parent directory must already exist.'
}
$binaryItem = Get-Item -LiteralPath $BinaryPath -Force
if ($binaryItem -isnot [IO.FileInfo]) { throw 'BinaryPath must refer to an ordinary executable file.' }
$limitations = [Collections.Generic.List[string]]::new()
$limitations.Add('Environment observation only; does not establish a live FileMaster session or pass an acceptance case.')
$limitations.Add('No source commit is inferred from executable version. Bind the binary hash using its build manifest.')
$limitations.Add('normalizedSelectedPath is FileInfo.FullName, not a resolved target of symbolic links or directory junctions. resolvedBinaryPath is null because final-handle path resolution is not performed.')

# Holding FileShare.Read rejects an ordinary concurrent update while hashing.
$binaryStream = [IO.File]::Open($binaryItem.FullName, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
try {
    $hashAlgorithm = [Security.Cryptography.SHA256]::Create()
    try { $hashBytes = $hashAlgorithm.ComputeHash($binaryStream) } finally { $hashAlgorithm.Dispose() }
    $binarySize = $binaryStream.Length
    $versionInfo = [Diagnostics.FileVersionInfo]::GetVersionInfo($binaryItem.FullName)
    $binaryItem.Refresh()
    $binaryVersion = $versionInfo.ProductVersion
    if ([string]::IsNullOrWhiteSpace($binaryVersion)) { $binaryVersion = $null }
    $binary = [ordered]@{
        binaryPath = $BinaryPath
        normalizedSelectedPath = $binaryItem.FullName
        resolvedBinaryPath = $null
        sizeBytes = $binarySize
        sha256 = ([BitConverter]::ToString($hashBytes)).Replace('-', '').ToLowerInvariant()
        modifiedAt = $binaryItem.LastWriteTimeUtc.ToString('o')
        version = $binaryVersion
        versionSource = 'Selected executable VERSIONINFO ProductVersion; not inferred from source'
    }
} finally { $binaryStream.Dispose() }

# Native calls below only inspect metadata. In particular, there is no SetDpi* call.
if (-not ('FileMasterAcceptance.EnvironmentNativeV1' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;

namespace FileMasterAcceptance {
    public sealed class DisplayObservation {
        public string Id;
        public bool Primary;
        public int? X;
        public int? Y;
        public uint? Width;
        public uint? Height;
        public uint? RefreshHz;
        public uint? EffectiveDpi;
        public string DpiSource;
        public uint? ReportedDpiX;
        public uint? ReportedDpiY;
        public string GeometrySource;
    }
    public static class EnvironmentNativeV1 {
        [StructLayout(LayoutKind.Sequential)] private struct RECT { public int Left, Top, Right, Bottom; }
        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)] private struct MONITORINFOEX {
            public int Size; public RECT Monitor; public RECT Work; public uint Flags;
            [MarshalAs(UnmanagedType.ByValTStr, SizeConst=32)] public string Device;
        }
        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)] private struct DEVMODE {
            [MarshalAs(UnmanagedType.ByValTStr, SizeConst=32)] public string Device;
            public ushort SpecVersion, DriverVersion, Size, DriverExtra;
            public uint Fields; public int PositionX, PositionY;
            public uint Orientation, FixedOutput;
            public short Color, Duplex, YResolution, TTOption, Collate;
            [MarshalAs(UnmanagedType.ByValTStr, SizeConst=32)] public string FormName;
            public ushort LogPixels;
            public uint BitsPerPel, Width, Height, Flags, Frequency, IcmMethod, IcmIntent;
            public uint MediaType, DitherType, Reserved1, Reserved2, PanningWidth, PanningHeight;
        }
        private delegate bool MonitorCallback(IntPtr monitor, IntPtr dc, ref RECT rect, IntPtr data);
        private delegate bool WindowCallback(IntPtr window, IntPtr data);
        [DllImport("user32.dll")] private static extern bool EnumDisplayMonitors(IntPtr dc, IntPtr rect, MonitorCallback callback, IntPtr data);
        [DllImport("user32.dll", CharSet=CharSet.Unicode)] private static extern bool GetMonitorInfo(IntPtr monitor, ref MONITORINFOEX info);
        [DllImport("user32.dll", CharSet=CharSet.Unicode)] private static extern bool EnumDisplaySettings(string device, uint mode, ref DEVMODE data);
        [DllImport("shcore.dll")] private static extern int GetDpiForMonitor(IntPtr monitor, int type, out uint x, out uint y);
        [DllImport("shcore.dll")] private static extern int GetProcessDpiAwareness(IntPtr process, out int awareness);
        [DllImport("user32.dll")] private static extern IntPtr GetThreadDpiAwarenessContext();
        [DllImport("user32.dll")] private static extern int GetAwarenessFromDpiAwarenessContext(IntPtr context);
        [DllImport("user32.dll")] private static extern IntPtr GetWindowDpiAwarenessContext(IntPtr window);
        [DllImport("user32.dll")] private static extern uint GetDpiForWindow(IntPtr window);
        [DllImport("user32.dll")] private static extern bool EnumWindows(WindowCallback callback, IntPtr data);
        [DllImport("user32.dll")] private static extern IntPtr MonitorFromWindow(IntPtr window, uint flags);
        [DllImport("user32.dll")] private static extern bool IsWindowVisible(IntPtr window);

        public static int ProcessAwareness() {
            int value;
            return GetProcessDpiAwareness(IntPtr.Zero, out value) == 0 ? value : -1;
        }
        public static int ThreadAwareness() { return GetAwarenessFromDpiAwarenessContext(GetThreadDpiAwarenessContext()); }
        public static DisplayObservation[] Collect() {
            if (Marshal.SizeOf(typeof(DEVMODE)) != 220 || Marshal.SizeOf(typeof(MONITORINFOEX)) != 104)
                throw new InvalidOperationException("Unexpected native display structure size");
            // A visible per-monitor-aware window provides actual monitor DPI without
            // changing this PowerShell process/thread's awareness or creating a window.
            // Window titles, text, process identity and handles are never returned.
            Dictionary<IntPtr, uint> windowDpi = new Dictionary<IntPtr, uint>();
            WindowCallback windowCallback = delegate(IntPtr window, IntPtr unused) {
                if (IsWindowVisible(window) && GetAwarenessFromDpiAwarenessContext(GetWindowDpiAwarenessContext(window)) == 2) {
                    IntPtr monitor = MonitorFromWindow(window, 0);
                    uint dpi = GetDpiForWindow(window);
                    if (monitor != IntPtr.Zero && dpi > 0 && MonitorFromWindow(window, 0) == monitor) windowDpi[monitor] = dpi;
                }
                return true;
            };
            if (!EnumWindows(windowCallback, IntPtr.Zero)) throw new InvalidOperationException("Window DPI metadata enumeration failed");
            int processAwareness = ProcessAwareness();
            int threadAwareness = ThreadAwareness();
            List<DisplayObservation> result = new List<DisplayObservation>();
            bool metadataFailed = false;
            MonitorCallback callback = delegate(IntPtr monitor, IntPtr dc, ref RECT rect, IntPtr unused) {
                MONITORINFOEX info = new MONITORINFOEX(); info.Size = Marshal.SizeOf(typeof(MONITORINFOEX));
                // Do not throw managed exceptions through the unmanaged callback boundary.
                if (!GetMonitorInfo(monitor, ref info)) { metadataFailed = true; return false; }
                DEVMODE mode = new DEVMODE(); mode.Size = (ushort)Marshal.SizeOf(typeof(DEVMODE));
                bool modeRead = EnumDisplaySettings(info.Device, 0xffffffff, ref mode);
                DisplayObservation item = new DisplayObservation();
                item.Id = info.Device; item.Primary = (info.Flags & 1) != 0;
                item.GeometrySource = modeRead ? "EnumDisplaySettings ENUM_CURRENT_SETTINGS; physical pixels, no DPI virtualization" : "unknown: EnumDisplaySettings failed";
                if (modeRead) {
                    // DM_POSITION=0x20, DM_PELSWIDTH=0x80000, DM_PELSHEIGHT=0x100000.
                    if ((mode.Fields & 0x20) != 0) { item.X = mode.PositionX; item.Y = mode.PositionY; }
                    if ((mode.Fields & 0x80000) != 0) item.Width = mode.Width;
                    if ((mode.Fields & 0x100000) != 0) item.Height = mode.Height;
                    if ((mode.Fields & 0x400000) != 0 && mode.Frequency > 1) item.RefreshHz = mode.Frequency;
                }
                uint actualDpi;
                if (windowDpi.TryGetValue(monitor, out actualDpi)) {
                    item.EffectiveDpi = actualDpi;
                    item.DpiSource = "GetDpiForWindow on an existing visible per-monitor-aware window on this monitor";
                } else {
                    item.DpiSource = "unknown: no per-monitor-aware window supplied a DPI observation; confirm Windows display settings";
                }
                // GetDpiForMonitor can report 96/system DPI in legacy PowerShell.
                // Never turn that value into monitor scale unless process semantics prove it.
                if (threadAwareness != 2) {
                    uint x, y;
                    if (GetDpiForMonitor(monitor, 0, out x, out y) == 0) {
                        item.ReportedDpiX = x; item.ReportedDpiY = y;
                        if (!item.EffectiveDpi.HasValue && processAwareness == 2 && x == y && x > 0) {
                            item.EffectiveDpi = x;
                            item.DpiSource = "GetDpiForMonitor with PROCESS_PER_MONITOR_DPI_AWARE; caller thread is not per-monitor-aware";
                        }
                    }
                }
                result.Add(item); return true;
            };
            if (!EnumDisplayMonitors(IntPtr.Zero, IntPtr.Zero, callback, IntPtr.Zero) || metadataFailed)
                throw new InvalidOperationException("Display enumeration failed");
            return result.ToArray();
        }
    }
}
'@
}

$displays = $null
$dpiAwareness = $null
try {
    $dpiAwareness = [ordered]@{
        process = [FileMasterAcceptance.EnvironmentNativeV1]::ProcessAwareness()
        thread = [FileMasterAcceptance.EnvironmentNativeV1]::ThreadAwareness()
        values = '-1=unknown; 0=unaware; 1=system-aware; 2=per-monitor-aware'
        changedByCollector = $false
    }
    $displays = @([FileMasterAcceptance.EnvironmentNativeV1]::Collect() | ForEach-Object {
        $scale = $null
        $effectiveDpi = $null
        if ($null -ne $_.EffectiveDpi) {
            $effectiveDpi = [ordered]@{ x = $_.EffectiveDpi; y = $_.EffectiveDpi }
            $scale = [ordered]@{ x = [double]$_.EffectiveDpi / 96.0; y = [double]$_.EffectiveDpi / 96.0; source = 'observed effective DPI / 96' }
        }
        [ordered]@{
            id = $_.Id
            primary = $_.Primary
            origin = [ordered]@{ x = $_.X; y = $_.Y; unit = 'physical_pixel' }
            logicalSize = $null
            pixelSize = [ordered]@{ width = $_.Width; height = $_.Height; unit = 'physical_pixel' }
            scale = $scale
            effectiveDpi = $effectiveDpi
            dpiSource = $_.DpiSource
            reportedDpi = [ordered]@{ x = $_.ReportedDpiX; y = $_.ReportedDpiY; source = 'GetDpiForMonitor raw report, may be virtualized/system DPI; do not treat as monitor effective DPI' }
            geometrySource = $_.GeometrySource
            refreshHz = $_.RefreshHz
        }
    })
} catch {
    $displays = $null
    $limitations.Add('Native display metadata could not be collected; displays is null. Verify resolution, origin and scaling manually.')
}
$limitations.Add('Display DPI may be null if no reliable per-monitor-aware observation is available. Raw reportedDpi may be 96/system DPI; it is not proof of the selected monitor scaling.')
$limitations.Add('Display/window metadata is a point-in-time observation; movement or display reconfiguration during collection can require a fresh capture.')

try {
    $windows = Get-CimInstance -ClassName Win32_OperatingSystem
    $operatingSystem = [ordered]@{ platform = 'win32'; name = $windows.Caption; version = $windows.Version; build = $windows.BuildNumber; architecture = $windows.OSArchitecture; architectureSource = 'Win32_OperatingSystem.OSArchitecture (reported OS architecture/bitness)' }
} catch {
    $operatingSystem = [ordered]@{ platform = 'win32'; name = 'Windows'; version = [Environment]::OSVersion.Version.ToString(); build = $null; architecture = $null; architectureSource = $null }
    $limitations.Add('Win32_OperatingSystem query failed; OS version is the runtime report, build and OS architecture are null. Process architecture is reported separately.')
}
$network = $null
if ($NetworkDescription) { $network = [ordered]@{ description = $NetworkDescription; source = 'operator_supplied' } }
$target = $null
if ($TargetName) { $target = [ordered]@{ name = $TargetName; version = $TargetVersion; source = 'operator_supplied' } }
$observation = [ordered]@{
    schemaVersion = 1
    kind = 'filemaster_environment'
    observationId = [Guid]::NewGuid().ToString()
    observedAt = [DateTime]::UtcNow.ToString('o')
    role = $Role
    collector = [ordered]@{ name = 'Collect-Environment.ps1'; nodeVersion = $null; powerShellVersion = $PSVersionTable.PSVersion.ToString(); processArchitecture = $env:PROCESSOR_ARCHITECTURE }
    machine = [ordered]@{ name = [Environment]::MachineName; identitySource = 'OS hostname; not a FileMaster certificate identity' }
    os = $operatingSystem
    filemaster = $binary
    source = $null
    displays = $displays
    dpiAwareness = $dpiAwareness
    network = $network
    targetApplication = $target
    limitations = $limitations.ToArray()
}
$json = $observation | ConvertTo-Json -Depth 15
$bytes = [Text.UTF8Encoding]::new($false).GetBytes($json + "`n")
$outputStream = [IO.File]::Open($OutputPath, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
try { $outputStream.Write($bytes, 0, $bytes.Length); $outputStream.Flush($true) } finally { $outputStream.Dispose() }
Write-Output ('Environment observation saved: ' + $OutputPath)
