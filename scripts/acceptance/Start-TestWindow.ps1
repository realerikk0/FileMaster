# Windows-only acceptance target. It never injects input or reads the clipboard.
# Run in a fresh Windows PowerShell 5.1 STA process; see the adjacent README.
[CmdletBinding()]
param(
    [string]$OutputDirectory,
    [switch]$RecordTestText,
    [switch]$ValidateOnly
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if ($env:OS -ne 'Windows_NT') { throw 'This fixture requires Windows 11 and Windows PowerShell 5.1.' }
if ($PSVersionTable.PSEdition -ne 'Desktop' -or $PSVersionTable.PSVersion.Major -ne 5 -or $PSVersionTable.PSVersion.Minor -lt 1) {
    throw 'Use Windows PowerShell 5.1 (powershell.exe), not PowerShell Core.'
}
if ([Threading.Thread]::CurrentThread.GetApartmentState() -ne [Threading.ApartmentState]::STA) {
    throw 'Start powershell.exe with -STA.'
}

Add-Type -AssemblyName PresentationFramework, PresentationCore, WindowsBase
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;
namespace FileMasterAcceptance {
    public static class Native {
        [StructLayout(LayoutKind.Sequential)]
        public struct Rect { public int Left, Top, Right, Bottom; }
        [DllImport("user32.dll")]
        public static extern bool GetWindowRect(IntPtr window, out Rect rect);
        [DllImport("user32.dll")]
        public static extern uint GetDpiForWindow(IntPtr window);
        [DllImport("user32.dll")]
        public static extern short GetAsyncKeyState(int key);
        [DllImport("user32.dll", SetLastError = true)]
        public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
        [DllImport("user32.dll")]
        private static extern IntPtr GetThreadDpiAwarenessContext();
        [DllImport("user32.dll")]
        private static extern IntPtr GetWindowDpiAwarenessContext(IntPtr window);
        [DllImport("user32.dll")]
        private static extern bool AreDpiAwarenessContextsEqual(IntPtr first, IntPtr second);
        public static bool IsPerMonitorV2Thread() {
            return AreDpiAwarenessContextsEqual(GetThreadDpiAwarenessContext(), new IntPtr(-4));
        }
        public static bool IsPerMonitorV2Window(IntPtr window) {
            return window != IntPtr.Zero && AreDpiAwarenessContextsEqual(GetWindowDpiAwarenessContext(window), new IntPtr(-4));
        }
        [DllImport("user32.dll", SetLastError = true)]
        private static extern IntPtr OpenInputDesktop(uint flags, bool inherit, uint access);
        [DllImport("user32.dll")]
        private static extern bool CloseDesktop(IntPtr desktop);
        [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern bool GetUserObjectInformation(IntPtr handle, int index, StringBuilder value, int length, out int needed);
        [DllImport("kernel32.dll")]
        private static extern uint GetCurrentProcessId();
        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool ProcessIdToSessionId(uint process, out uint session);
        [DllImport("user32.dll")]
        private static extern IntPtr GetForegroundWindow();
        [DllImport("user32.dll", SetLastError = true)]
        private static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);
        [DllImport("wtsapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern bool WTSQuerySessionInformation(IntPtr server, uint session, int information, out IntPtr buffer, out uint bytes);
        [DllImport("wtsapi32.dll")]
        private static extern void WTSFreeMemory(IntPtr buffer);
        public static string InputObservationUnavailableReason() {
            uint session;
            if (!ProcessIdToSessionId(GetCurrentProcessId(), out session)) return "process_session_unavailable";
            IntPtr stateBuffer = IntPtr.Zero;
            uint stateBytes;
            try {
                // WTSConnectState = 8; WTSActive = 0. A disconnected session may
                // still have a Default desktop but cannot supply usable input state.
                if (!WTSQuerySessionInformation(IntPtr.Zero, session, 8, out stateBuffer, out stateBytes)
                    || stateBuffer == IntPtr.Zero || stateBytes < 4 || Marshal.ReadInt32(stateBuffer) != 0)
                    return "session_not_active_or_unreadable";
            } finally { if (stateBuffer != IntPtr.Zero) WTSFreeMemory(stateBuffer); }
            IntPtr foreground = GetForegroundWindow();
            uint foregroundProcess, foregroundSession;
            if (foreground == IntPtr.Zero || GetWindowThreadProcessId(foreground, out foregroundProcess) == 0
                || !ProcessIdToSessionId(foregroundProcess, out foregroundSession) || foregroundSession != session)
                return "foreground_session_unavailable";
            IntPtr desktop = OpenInputDesktop(0, false, 1);
            if (desktop == IntPtr.Zero) return "input_desktop_unreadable";
            try {
                StringBuilder name = new StringBuilder(256);
                int needed;
                if (!GetUserObjectInformation(desktop, 2, name, name.Capacity * 2, out needed)
                    || !String.Equals(name.ToString(), "Default", StringComparison.OrdinalIgnoreCase))
                    return "ordinary_input_desktop_unavailable";
            } finally { CloseDesktop(desktop); }
            if (GetForegroundWindow() != foreground) return "foreground_changed_during_observation";
            return null;
        }
    }
}
'@

$xaml = @'
<Window xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation"
        xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml"
        Title="FileMaster Acceptance - isolated WPF target" Width="1040" Height="860"
        MinWidth="600" MinHeight="480" WindowStartupLocation="CenterScreen"
        AutomationProperties.AutomationId="fixture.window"
        AutomationProperties.Name="FileMaster isolated acceptance target">
  <Window.Resources>
    <Style TargetType="Button"><Setter Property="Margin" Value="3"/><Setter Property="Padding" Value="8,5"/></Style>
    <Style TargetType="GroupBox"><Setter Property="Margin" Value="0,6,0,0"/><Setter Property="Padding" Value="8"/></Style>
  </Window.Resources>
  <DockPanel Margin="12">
    <StackPanel DockPanel.Dock="Top">
      <TextBlock Text="FileMaster acceptance target - test data only" FontSize="18" FontWeight="Bold"/>
      <TextBlock Text="This window observes received events. It cannot identify their source or confirm FileMaster injection." TextWrapping="Wrap"/>
      <TextBlock Name="PrivacyStatus" Foreground="DarkBlue" TextWrapping="Wrap" AutomationProperties.AutomationId="fixture.privacy"/>
      <TextBlock Name="EventStatus" Text="No input observed yet" TextWrapping="Wrap" AutomationProperties.AutomationId="fixture.event.status"/>
      <TextBlock Name="KeyStateStatus" Text="Global modifier / mouse state: unknown" TextWrapping="Wrap" AutomationProperties.AutomationId="fixture.key.state"/>
      <TextBlock Name="LogStatus" Text="Evidence log not started" TextWrapping="Wrap" AutomationProperties.AutomationId="fixture.log.status"/>
    </StackPanel>
    <ScrollViewer VerticalScrollBarVisibility="Auto" HorizontalScrollBarVisibility="Disabled">
      <StackPanel>
        <GroupBox Header="Text and UI Automation">
          <StackPanel>
            <TextBlock Text="Editable test text (multiline; Enter inserts a newline)"/>
            <TextBox Name="Editor" Height="95" AcceptsReturn="True" AcceptsTab="True" MaxLength="65536"
                     VerticalScrollBarVisibility="Auto" HorizontalScrollBarVisibility="Auto"
                     AutomationProperties.AutomationId="fixture.editor" AutomationProperties.Name="Editable test text"/>
            <TextBlock Name="TextStatus" Text="UTF-16 length: 0" AutomationProperties.AutomationId="fixture.text.status"/>
            <TextBox Name="ReadOnlyText" IsReadOnly="True" Text="Read-only acceptance value" Margin="0,4"
                     AutomationProperties.AutomationId="fixture.readonly" AutomationProperties.Name="Read-only test text"/>
            <DockPanel>
              <TextBlock Text="Password (never recorded): " VerticalAlignment="Center"/>
              <PasswordBox Name="PasswordInput" Width="220" HorizontalAlignment="Left" MaxLength="128"
                           AutomationProperties.AutomationId="fixture.password" AutomationProperties.Name="Test password"/>
            </DockPanel>
            <WrapPanel>
              <Button Name="Increment" Content="Increment" AutomationProperties.AutomationId="fixture.increment"/>
              <TextBlock Name="Counter" Text="Count: 0" VerticalAlignment="Center" Margin="8,0"
                         AutomationProperties.AutomationId="fixture.counter"/>
              <Button Name="DuplicateOne" Content="Same name" AutomationProperties.AutomationId="fixture.duplicate.one"/>
              <Button Name="DuplicateTwo" Content="Same name" AutomationProperties.AutomationId="fixture.duplicate.two"/>
              <Button Name="DisabledButton" Content="Disabled" IsEnabled="False" AutomationProperties.AutomationId="fixture.disabled"/>
            </WrapPanel>
            <WrapPanel>
              <Button Name="ReplaceNode" Content="Replace dynamic node" AutomationProperties.AutomationId="fixture.replace.node"/>
              <ContentControl Name="DynamicHost" AutomationProperties.AutomationId="fixture.dynamic.host"/>
              <TextBlock Name="DynamicStatus" Text="Node generation: 0" VerticalAlignment="Center" Margin="8,0"
                         AutomationProperties.AutomationId="fixture.dynamic.status"/>
              <Button Name="Snapshot" Content="Record geometry" AutomationProperties.AutomationId="fixture.snapshot"/>
              <Button Name="Reset" Content="Reset test text and count" AutomationProperties.AutomationId="fixture.reset"/>
            </WrapPanel>
          </StackPanel>
        </GroupBox>
        <GroupBox Header="Physical coordinate targets (all buttons are independently identified)">
          <Grid Height="170">
            <Grid.RowDefinitions><RowDefinition/><RowDefinition/><RowDefinition/></Grid.RowDefinitions>
            <Grid.ColumnDefinitions><ColumnDefinition/><ColumnDefinition/><ColumnDefinition/></Grid.ColumnDefinitions>
            <Button Name="TargetNW" Grid.Row="0" Grid.Column="0" Content="NW" AutomationProperties.AutomationId="fixture.target.nw"/>
            <Button Name="TargetN" Grid.Row="0" Grid.Column="1" Content="N" AutomationProperties.AutomationId="fixture.target.n"/>
            <Button Name="TargetNE" Grid.Row="0" Grid.Column="2" Content="NE" AutomationProperties.AutomationId="fixture.target.ne"/>
            <Button Name="TargetW" Grid.Row="1" Grid.Column="0" Content="W" AutomationProperties.AutomationId="fixture.target.w"/>
            <Button Name="TargetC" Grid.Row="1" Grid.Column="1" Content="Center" AutomationProperties.AutomationId="fixture.target.center"/>
            <Button Name="TargetE" Grid.Row="1" Grid.Column="2" Content="E" AutomationProperties.AutomationId="fixture.target.e"/>
            <Button Name="TargetSW" Grid.Row="2" Grid.Column="0" Content="SW" AutomationProperties.AutomationId="fixture.target.sw"/>
            <Button Name="TargetS" Grid.Row="2" Grid.Column="1" Content="S" AutomationProperties.AutomationId="fixture.target.s"/>
            <Button Name="TargetSE" Grid.Row="2" Grid.Column="2" Content="SE" AutomationProperties.AutomationId="fixture.target.se"/>
          </Grid>
        </GroupBox>
        <GroupBox Header="Drag test (drag the blue square)">
          <Canvas Name="DragCanvas" Height="95" Background="#FFE9EFF5" ClipToBounds="True" AutomationProperties.AutomationId="fixture.drag.canvas">
            <Thumb Name="DragHandle" Width="36" Height="36" Canvas.Left="12" Canvas.Top="12"
                   AutomationProperties.AutomationId="fixture.drag.handle" AutomationProperties.Name="Draggable test square">
              <Thumb.Template><ControlTemplate TargetType="Thumb"><Border Background="SteelBlue" BorderBrush="Navy" BorderThickness="2"/></ControlTemplate></Thumb.Template>
            </Thumb>
          </Canvas>
        </GroupBox>
        <GroupBox Header="Two-axis scrolling (positive wheel values here are raw Windows units)">
          <StackPanel>
            <TextBlock Name="ScrollStatus" Text="Offsets in WPF DIPs: x=0, y=0" AutomationProperties.AutomationId="fixture.scroll.status"/>
            <ScrollViewer Name="ScrollArea" Height="160" HorizontalScrollBarVisibility="Auto" VerticalScrollBarVisibility="Auto"
                          AutomationProperties.AutomationId="fixture.scroll.area" CanContentScroll="False">
              <Canvas Width="1600" Height="900" Background="#FFF4F0E8">
                <TextBlock Canvas.Left="10" Canvas.Top="10" Text="TOP LEFT (0,0)" FontSize="20"/>
                <TextBlock Canvas.Left="1300" Canvas.Top="10" Text="TOP RIGHT" FontSize="20"/>
                <TextBlock Canvas.Left="10" Canvas.Top="820" Text="BOTTOM LEFT" FontSize="20"/>
                <TextBlock Canvas.Left="1300" Canvas.Top="820" Text="BOTTOM RIGHT" FontSize="20"/>
                <Rectangle Canvas.Left="450" Canvas.Top="250" Width="600" Height="300" Stroke="SteelBlue" StrokeThickness="4" Fill="#FFF0F8FF"/>
                <TextBlock Canvas.Left="600" Canvas.Top="380" Text="CENTER" FontSize="30"/>
              </Canvas>
            </ScrollViewer>
          </StackPanel>
        </GroupBox>
      </StackPanel>
    </ScrollViewer>
  </DockPanel>
</Window>
'@

# Validation parses the actual XAML, resolves all named targets and checks IDs,
# without opening a window, making a log directory or inspecting other windows.
$script:previousDpiContext = [FileMasterAcceptance.Native]::SetThreadDpiAwarenessContext([IntPtr](-4))
if ($script:previousDpiContext -eq [IntPtr]::Zero) {
    throw 'Cannot enable per-monitor-v2 DPI awareness. No physical-pixel geometry will be reported.'
}
if (-not [FileMasterAcceptance.Native]::IsPerMonitorV2Thread()) {
    [void][FileMasterAcceptance.Native]::SetThreadDpiAwarenessContext($script:previousDpiContext)
    throw 'Per-monitor-v2 thread awareness could not be verified. No physical-pixel geometry will be reported.'
}
$reader = [System.Xml.XmlNodeReader]::new([xml]$xaml)
try { $script:fixtureWindow = [Windows.Markup.XamlReader]::Load($reader) } finally { $reader.Close() }
$script:controls = @{}
$names = @('PrivacyStatus','EventStatus','KeyStateStatus','LogStatus','Editor','ReadOnlyText','PasswordInput',
    'TextStatus','Increment','Counter','DuplicateOne','DuplicateTwo','DisabledButton','ReplaceNode','DynamicHost',
    'DynamicStatus','Snapshot','Reset','TargetNW','TargetN','TargetNE','TargetW','TargetC','TargetE','TargetSW',
    'TargetS','TargetSE','DragCanvas','DragHandle','ScrollStatus','ScrollArea')
foreach ($name in $names) {
    $element = $script:fixtureWindow.FindName($name)
    if ($null -eq $element) { throw "XAML target not found: $name" }
    if ([string]::IsNullOrEmpty([Windows.Automation.AutomationProperties]::GetAutomationId($element))) {
        throw "XAML target has no AutomationId: $name"
    }
    $script:controls[$name] = $element
}
if ($ValidateOnly) {
    if ($script:previousDpiContext -ne [IntPtr]::Zero) {
        [void][FileMasterAcceptance.Native]::SetThreadDpiAwarenessContext($script:previousDpiContext)
    }
    Write-Output 'PASS: PowerShell entry checks and WPF XAML load; 31 named targets resolved. No window was shown. This is not remote-input or UIA acceptance.'
    return
}
if ([string]::IsNullOrWhiteSpace($OutputDirectory)) { throw 'Supply a new -OutputDirectory for this run.' }
$script:outputPath = [IO.Path]::GetFullPath($OutputDirectory)
if ([IO.Directory]::Exists($script:outputPath) -or [IO.File]::Exists($script:outputPath)) {
    throw 'OutputDirectory already exists; choose a new run directory. Existing evidence is never overwritten.'
}

# CreateDirectory alone is not exclusive. A random staging directory is populated
# and moved into place using a non-overwriting Directory.Move before the UI opens.
$parentPath = [IO.Path]::GetDirectoryName($script:outputPath)
if ([string]::IsNullOrEmpty($parentPath)) { throw 'OutputDirectory must have a parent directory.' }
[void][IO.Directory]::CreateDirectory($parentPath)
$stagingPath = Join-Path $parentPath ('.filemaster-fixture-' + [Guid]::NewGuid().ToString('N'))
[void][IO.Directory]::CreateDirectory($stagingPath)
try { [IO.Directory]::Move($stagingPath, $script:outputPath) }
catch { [IO.Directory]::Delete($stagingPath); throw }

$script:clock = [Diagnostics.Stopwatch]::StartNew()
$script:eventSequence = 0
$script:count = 0
$script:dynamicGeneration = 0
$script:logFailed = $false
$script:fixtureFailed = $false
$script:lastMotionMs = -100.0
$script:lastGlobalState = '<unobserved>'
$script:windowHandle = [IntPtr]::Zero
$script:windowSource = $null
$script:logStream = [IO.FileStream]::new((Join-Path $script:outputPath 'events.jsonl'), [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::Read)
$script:logWriter = [IO.StreamWriter]::new($script:logStream, [Text.UTF8Encoding]::new($false))
$script:logWriter.AutoFlush = $true

function Write-FixtureEvent([string]$Kind, [hashtable]$Details = @{}) {
    if ($script:logFailed) { return }
    try {
        if ($script:eventSequence -ge 20000 -or $script:logStream.Length -ge 16MB) {
            throw 'Evidence log limit reached (20,000 events / 16 MiB). Start a new run.'
        }
        $script:eventSequence++
        $record = [ordered]@{
            sequence = $script:eventSequence
            observedAt = [DateTimeOffset]::UtcNow.ToString('o')
            elapsedMs = [Math]::Round($script:clock.Elapsed.TotalMilliseconds, 3)
            kind = $Kind
            source = 'wpf_fixture_observation'
            details = $Details
        }
        $script:logWriter.WriteLine(($record | ConvertTo-Json -Depth 12 -Compress))
        $script:controls.LogStatus.Text = 'Evidence events: ' + $script:eventSequence
    } catch {
        $script:logFailed = $true
        $script:controls.LogStatus.Text = 'LOG FAILED - this run is incomplete: ' + $_.Exception.Message
        $script:controls.LogStatus.Foreground = [Windows.Media.Brushes]::Red
        Write-Warning $script:controls.LogStatus.Text
    }
}

function Get-TargetId($Element) {
    $node = $Element
    while ($null -ne $node) {
        if ($node -is [Windows.DependencyObject]) {
            $id = [Windows.Automation.AutomationProperties]::GetAutomationId($node)
            if (-not [string]::IsNullOrEmpty($id)) { return $id }
        }
        if ($node -is [Windows.Media.Visual]) { $node = [Windows.Media.VisualTreeHelper]::GetParent($node) }
        elseif ($node -is [Windows.FrameworkContentElement]) { $node = $node.Parent }
        else { break }
    }
    return 'unknown'
}

function Assert-PhysicalCoordinates {
    if (-not [FileMasterAcceptance.Native]::IsPerMonitorV2Window($script:windowHandle) -or
        -not [FileMasterAcceptance.Native]::IsPerMonitorV2Thread()) {
        $script:fixtureFailed = $true
        throw 'Window/thread DPI awareness is not verified as per-monitor-v2; physical-pixel observations stopped.'
    }
}

function Get-ElementRect($Element) {
    Assert-PhysicalCoordinates
    $topLeft = $Element.PointToScreen([Windows.Point]::new(0, 0))
    $bottomRight = $Element.PointToScreen([Windows.Point]::new($Element.ActualWidth, $Element.ActualHeight))
    return @{
        x = $topLeft.X; y = $topLeft.Y
        width = $bottomRight.X - $topLeft.X; height = $bottomRight.Y - $topLeft.Y
        centerX = ($topLeft.X + $bottomRight.X) / 2
        centerY = ($topLeft.Y + $bottomRight.Y) / 2
        visible = $Element.IsVisible
        # Bounds may be clipped by an ancestor ScrollViewer. An offscreen center
        # is not a usable input target; the actual UIA IsOffscreen is separate.
        coordinateSpace = 'remote_physical_screen_pixels'
    }
}

function Write-Geometry {
    if ($script:windowHandle -eq [IntPtr]::Zero) { return }
    $rect = New-Object FileMasterAcceptance.Native+Rect
    $hasRect = [FileMasterAcceptance.Native]::GetWindowRect($script:windowHandle, [ref]$rect)
    $windowRect = $null
    if ($hasRect) { $windowRect = @{ x = $rect.Left; y = $rect.Top; width = $rect.Right - $rect.Left; height = $rect.Bottom - $rect.Top } }
    $windowDpi = [FileMasterAcceptance.Native]::GetDpiForWindow($script:windowHandle)
    $reportedDpi = $null
    if ($windowDpi -gt 0) { $reportedDpi = $windowDpi }
    $targets = @{}
    foreach ($name in @('Editor','Increment','TargetNW','TargetN','TargetNE','TargetW','TargetC','TargetE','TargetSW','TargetS','TargetSE','DragHandle','ScrollArea')) {
        $targets[(Get-TargetId $script:controls[$name])] = Get-ElementRect $script:controls[$name]
    }
    Write-FixtureEvent 'geometry' @{
        hwnd = $script:windowHandle.ToInt64().ToString()
        processId = $PID
        dpi = $reportedDpi
        dpiAwareness = 'per-monitor-v2 verified on window and calling thread'
        windowRectAvailable = $hasRect
        windowRect = $windowRect
        targets = $targets
    }
}

function New-DynamicNode {
    $script:dynamicGeneration++
    $button = New-Object Windows.Controls.Button
    $button.Content = 'Dynamic target'
    $button.Tag = $script:dynamicGeneration
    [Windows.Automation.AutomationProperties]::SetAutomationId($button, 'fixture.dynamic.target')
    $button.Add_Click({ param($sender, $eventArgs)
        Write-FixtureEvent 'dynamic_invoked' @{
            nodeGeneration = [int]$sender.Tag
            currentGeneration = $script:dynamicGeneration
            isCurrentNode = [object]::ReferenceEquals($sender, $script:controls.DynamicHost.Content)
        }
    })
    $script:controls.DynamicHost.Content = $button
    $script:controls.DynamicStatus.Text = 'Node generation: ' + $script:dynamicGeneration
    Write-FixtureEvent 'node_replaced' @{ nodeGeneration = $script:dynamicGeneration }
}

function Record-Pointer($Event, [string]$Kind) {
    Assert-PhysicalCoordinates
    $point = $Event.GetPosition($script:fixtureWindow)
    $screen = $script:fixtureWindow.PointToScreen($point)
    $details = @{
        targetId = Get-TargetId $Event.OriginalSource
        windowDip = @{ x = $point.X; y = $point.Y }
        screenPx = @{ x = $screen.X; y = $screen.Y }
        left = $Event.LeftButton.ToString(); right = $Event.RightButton.ToString(); middle = $Event.MiddleButton.ToString()
    }
    if ($Event -is [Windows.Input.MouseButtonEventArgs]) {
        $details.button = $Event.ChangedButton.ToString()
        $details.clickCount = $Event.ClickCount
    }
    Write-FixtureEvent $Kind $details
    $script:controls.EventStatus.Text = ('{0}: {1} at screen ({2:0.##}, {3:0.##})' -f $Kind, $details.targetId, $screen.X, $screen.Y)
}

# Text keys are intentionally redacted even with RecordTestText: the opt-in only
# records this fixture's Editor value, never password input or another window.
function Record-Key($Event, [string]$Kind) {
    if ($script:controls.PasswordInput.IsKeyboardFocusWithin) { return }
    $key = $Event.Key
    if ($key -eq [Windows.Input.Key]::System) { $key = $Event.SystemKey }
    $safeNames = @('LeftCtrl','RightCtrl','LeftAlt','RightAlt','LeftShift','RightShift','LWin','RWin',
        'Escape','Enter','Return','Tab','Left','Right','Up','Down','Home','End','PageUp','PageDown',
        'Back','Delete','Insert','F1','F2','F3','F4','F5','F6','F7','F8','F9','F10','F11','F12')
    $name = $key.ToString()
    if ($safeNames -notcontains $name) { $name = 'redacted_text_key' }
    Write-FixtureEvent $Kind @{
        targetId = Get-TargetId $Event.OriginalSource
        key = $name; modifiers = [Windows.Input.Keyboard]::Modifiers.ToString(); repeat = $Event.IsRepeat
    }
    $script:controls.EventStatus.Text = $Kind + ': ' + $name
}

$script:controls.PrivacyStatus.Text = if ($RecordTestText) {
    'OPT-IN ENABLED: Editor test text is recorded (maximum 65,536 UTF-16 units); never enter real secrets.'
} else { 'Privacy: no text values, text hashes, clipboard content or password keystrokes are recorded.' }

$script:controls.Editor.Add_TextChanged({
    $value = $script:controls.Editor.Text
    $script:controls.TextStatus.Text = 'UTF-16 length: ' + $value.Length
    $details = @{ targetId = 'fixture.editor'; utf16Length = $value.Length }
    if ($RecordTestText) {
        $details.text = $value.Substring(0, [Math]::Min(65536, $value.Length))
        $details.truncated = $value.Length -gt 65536
    }
    Write-FixtureEvent 'text_changed' $details
})
$script:controls.Increment.Add_Click({
    $script:count++
    $script:controls.Counter.Text = 'Count: ' + $script:count
    Write-FixtureEvent 'counter_changed' @{ targetId = 'fixture.increment'; count = $script:count }
})
foreach ($name in @('DuplicateOne','DuplicateTwo','TargetNW','TargetN','TargetNE','TargetW','TargetC','TargetE','TargetSW','TargetS','TargetSE')) {
    $script:controls[$name].Add_Click({ param($sender, $eventArgs)
        Write-FixtureEvent 'button_clicked' @{ targetId = Get-TargetId $sender }
    })
}
$script:controls.ReplaceNode.Add_Click({ New-DynamicNode })
$script:controls.Snapshot.Add_Click({ Write-Geometry })
$script:controls.Reset.Add_Click({
    $script:controls.Editor.Clear()
    $script:count = 0
    $script:controls.Counter.Text = 'Count: 0'
    Write-FixtureEvent 'fixture_reset' @{}
})
$script:controls.DragHandle.Add_DragStarted({ Write-FixtureEvent 'drag_started' @{ rect = Get-ElementRect $script:controls.DragHandle } })
$script:controls.DragHandle.Add_DragDelta({ param($sender, $eventArgs)
    $x = [Windows.Controls.Canvas]::GetLeft($sender) + $eventArgs.HorizontalChange
    $y = [Windows.Controls.Canvas]::GetTop($sender) + $eventArgs.VerticalChange
    $x = [Math]::Max(0, [Math]::Min($x, [Math]::Max(0, $script:controls.DragCanvas.ActualWidth - $sender.ActualWidth)))
    $y = [Math]::Max(0, [Math]::Min($y, [Math]::Max(0, $script:controls.DragCanvas.ActualHeight - $sender.ActualHeight)))
    [Windows.Controls.Canvas]::SetLeft($sender, $x)
    [Windows.Controls.Canvas]::SetTop($sender, $y)
})
$script:controls.DragHandle.Add_DragCompleted({ param($sender, $eventArgs)
    Write-FixtureEvent 'drag_completed' @{ rect = Get-ElementRect $sender; cancelled = $eventArgs.Canceled }
})
$script:controls.ScrollArea.Add_ScrollChanged({ param($sender, $eventArgs)
    $script:controls.ScrollStatus.Text = ('Offsets in WPF DIPs: x={0:0.##}, y={1:0.##}' -f $sender.HorizontalOffset, $sender.VerticalOffset)
    Write-FixtureEvent 'scroll_changed' @{ horizontalDip = $sender.HorizontalOffset; verticalDip = $sender.VerticalOffset }
})
$script:fixtureWindow.Add_PreviewMouseDown({ param($sender, $eventArgs) Record-Pointer $eventArgs 'pointer_down' })
$script:fixtureWindow.Add_PreviewMouseUp({ param($sender, $eventArgs) Record-Pointer $eventArgs 'pointer_up' })
$script:fixtureWindow.Add_PreviewMouseMove({ param($sender, $eventArgs)
    if (($eventArgs.LeftButton -eq [Windows.Input.MouseButtonState]::Pressed -or
         $eventArgs.RightButton -eq [Windows.Input.MouseButtonState]::Pressed -or
         $eventArgs.MiddleButton -eq [Windows.Input.MouseButtonState]::Pressed) -and
        $script:clock.Elapsed.TotalMilliseconds - $script:lastMotionMs -ge 100) {
        $script:lastMotionMs = $script:clock.Elapsed.TotalMilliseconds
        Record-Pointer $eventArgs 'pointer_drag_sample'
    }
})
$script:fixtureWindow.Add_PreviewMouseWheel({ param($sender, $eventArgs)
    Assert-PhysicalCoordinates
    $point = $eventArgs.GetPosition($script:fixtureWindow)
    $screen = $script:fixtureWindow.PointToScreen($point)
    Write-FixtureEvent 'wheel_vertical' @{ rawWindowsDelta = $eventArgs.Delta; screenPx = @{ x = $screen.X; y = $screen.Y }; targetId = Get-TargetId $eventArgs.OriginalSource }
})
$script:fixtureWindow.Add_PreviewKeyDown({ param($sender, $eventArgs) Record-Key $eventArgs 'key_down' })
$script:fixtureWindow.Add_PreviewKeyUp({ param($sender, $eventArgs) Record-Key $eventArgs 'key_up' })
$script:fixtureWindow.Add_Activated({ Write-FixtureEvent 'window_activated' @{} })
$script:fixtureWindow.Add_Deactivated({ Write-FixtureEvent 'window_deactivated' @{} })

$script:windowHook = [Windows.Interop.HwndSourceHook]{
    param([IntPtr]$hwnd, [int]$message, [IntPtr]$wParam, [IntPtr]$lParam, [ref]$handled)
    # WPF does not expose WM_MOUSEHWHEEL as a routed wheel event. Observe it and
    # give this fixture an explicit 40-DIP-per-tick horizontal behavior.
    if ($message -eq 0x020E) {
        Assert-PhysicalCoordinates
        $delta = ($wParam.ToInt64() -shr 16) -band 0xffff
        if ($delta -ge 32768) { $delta -= 65536 }
        $packed = $lParam.ToInt64()
        $x = $packed -band 0xffff; if ($x -ge 32768) { $x -= 65536 }
        $y = ($packed -shr 16) -band 0xffff; if ($y -ge 32768) { $y -= 65536 }
        Write-FixtureEvent 'wheel_horizontal' @{ rawWindowsDelta = $delta; screenPx = @{ x = $x; y = $y }; overScrollArea = $script:controls.ScrollArea.IsMouseOver }
        if ($script:controls.ScrollArea.IsMouseOver) {
            $script:controls.ScrollArea.ScrollToHorizontalOffset($script:controls.ScrollArea.HorizontalOffset + ($delta / 120.0 * 40.0))
            $handled.Value = $true
        }
    }
    return [IntPtr]::Zero
}
$script:fixtureWindow.Add_SourceInitialized({
    $script:windowHandle = [Windows.Interop.WindowInteropHelper]::new($script:fixtureWindow).Handle
    Assert-PhysicalCoordinates
    Write-FixtureEvent 'window_created' @{ windowDpiAwareness = 'per-monitor-v2 verified'; hwnd = $script:windowHandle.ToInt64().ToString() }
    $script:windowSource = [Windows.Interop.HwndSource]::FromHwnd($script:windowHandle)
    $script:windowSource.AddHook($script:windowHook)
})
$script:fixtureWindow.Add_Loaded({
    $script:fixtureWindow.Width = [Math]::Max(600, [Math]::Min(1040, [Windows.SystemParameters]::WorkArea.Width * 0.9))
    $script:fixtureWindow.Height = [Math]::Max(480, [Math]::Min(860, [Windows.SystemParameters]::WorkArea.Height * 0.9))
    $script:fixtureWindow.UpdateLayout()
    New-DynamicNode
    Write-Geometry
    # ShowDialog normally activates this test window. It does not explicitly
    # focus Editor; the user chooses and verifies the editable input target.
})
$script:fixtureWindow.Add_LocationChanged({ if ($script:fixtureWindow.IsLoaded) { Write-Geometry } })
$script:fixtureWindow.Add_SizeChanged({ if ($script:fixtureWindow.IsLoaded) { Write-Geometry } })

# Read-only global modifier/button observation also works when the fixture loses
# focus. It does not attribute ownership or prove where an event originated.
$script:stateTimer = New-Object Windows.Threading.DispatcherTimer
$script:stateTimer.Interval = [TimeSpan]::FromMilliseconds(100)
$script:stateTimer.Add_Tick({
    $unavailableReason = [FileMasterAcceptance.Native]::InputObservationUnavailableReason()
    $down = @()
    if ($null -eq $unavailableReason) {
        $keys = [ordered]@{ LeftCtrl = 0xA2; RightCtrl = 0xA3; LeftAlt = 0xA4; RightAlt = 0xA5; LeftShift = 0xA0; RightShift = 0xA1; LeftWin = 0x5B; RightWin = 0x5C; MouseLeft = 1; MouseRight = 2; MouseMiddle = 4 }
        $down = @($keys.Keys | Where-Object { ([int][FileMasterAcceptance.Native]::GetAsyncKeyState($keys[$_]) -band 0x8000) -ne 0 })
        $unavailableReason = [FileMasterAcceptance.Native]::InputObservationUnavailableReason()
    }
    if ($null -ne $unavailableReason) {
        $state = '<unavailable:' + $unavailableReason + '>'
        if ($state -ne $script:lastGlobalState) {
            $script:lastGlobalState = $state
            Write-FixtureEvent 'observed_global_modifier_mouse_state' @{
                stateAvailable = $false; down = $null; reason = $unavailableReason
                observationUncertainty = 'state_unavailable'; origin = 'unknown'; releaseConfirmed = $false
            }
        }
        $script:controls.KeyStateStatus.Text = 'Global modifier / mouse state: UNKNOWN (' + $unavailableReason + ')'
        return
    }
    $state = 'observed:' + ($down -join ',')
    if ($state -ne $script:lastGlobalState) {
        $script:lastGlobalState = $state
        Write-FixtureEvent 'observed_global_modifier_mouse_state' @{
            stateAvailable = $true; down = $down; origin = 'unknown'; nominalSamplingIntervalMs = 100
            observationUncertainty = 'GetAsyncKeyState zero may indicate unavailable access; no input ownership or release confirmation; state can change during sampling'
            releaseConfirmed = $false
        }
    }
    $script:controls.KeyStateStatus.Text = 'Global modifier / mouse observation (release unconfirmed): ' + $(if ($down.Count) { $down -join ',' } else { 'no down bits observed' })
})

$os = Get-ItemProperty -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
$metadata = [ordered]@{
    schemaVersion = 1
    fixture = 'FileMaster.WpfAcceptance'
    startedAt = [DateTimeOffset]::UtcNow.ToString('o')
    processId = $PID
    powershellVersion = $PSVersionTable.PSVersion.ToString()
    clrVersion = [Environment]::Version.ToString()
    os = @{ productName = $os.ProductName; build = $os.CurrentBuildNumber; revision = $os.UBR; architecture = $env:PROCESSOR_ARCHITECTURE }
    scriptSha256 = (Get-FileHash -LiteralPath $PSCommandPath -Algorithm SHA256).Hash.ToLowerInvariant()
    recordTestText = [bool]$RecordTestText
    keyTextRedacted = $true
    sourceAttribution = 'unknown'
    stopwatchFrequency = [Diagnostics.Stopwatch]::Frequency
    requestedDpiAwareness = 'per-monitor-v2'
    dpiContextChanged = $script:previousDpiContext -ne [IntPtr]::Zero
    globalKeyStateUse = 'supporting observation only; never confirms injected-input ownership or release'
    acceptanceStatus = 'not_run'
}
$metadataPath = Join-Path $script:outputPath 'environment.json'
$metadataStream = [IO.FileStream]::new($metadataPath, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::Read)
$metadataWriter = [IO.StreamWriter]::new($metadataStream, [Text.UTF8Encoding]::new($false))
try { $metadataWriter.WriteLine(($metadata | ConvertTo-Json -Depth 8)) } finally { $metadataWriter.Dispose() }
Write-FixtureEvent 'fixture_started' @{ recordTestText = [bool]$RecordTestText }
Write-Host ('Evidence directory: ' + $script:outputPath)
$script:stateTimer.Start()
try { [void]$script:fixtureWindow.ShowDialog() }
catch {
    $script:fixtureFailed = $true
    Write-FixtureEvent 'fixture_error' @{ exceptionType = $_.Exception.GetType().FullName }
    throw
}
finally {
    $script:stateTimer.Stop()
    if ($null -ne $script:windowSource -and -not $script:windowSource.IsDisposed) {
        $script:windowSource.RemoveHook($script:windowHook)
    }
    Write-FixtureEvent 'fixture_closed' @{ count = $script:count; logComplete = -not $script:logFailed -and -not $script:fixtureFailed }
    $script:logWriter.Dispose()
    if ($script:previousDpiContext -ne [IntPtr]::Zero) {
        [void][FileMasterAcceptance.Native]::SetThreadDpiAwarenessContext($script:previousDpiContext)
    }
}
if ($script:logFailed) { throw 'Fixture closed with incomplete evidence. Inspect the visible/logging error and repeat in a new run directory.' }
