# Fixed FileMaster helper. Requests arrive as JSON on stdin, never as script text.
# Started with -Mta, under the same token as FileMaster, with a bounded lifetime.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$script:WriteAttempted = $false
$stage='bootstrap'
try {
$utf8=[Text.UTF8Encoding]::new($false)
$outputWriter=[IO.StreamWriter]::new([Console]::OpenStandardOutput(),$utf8)
$inputReader=[IO.StreamReader]::new([Console]::OpenStandardInput(),$utf8)
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class FileMasterUiaNative {
 [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left,Top,Right,Bottom; }
 [StructLayout(LayoutKind.Sequential)] public struct GUI { public uint Size,Flags; public IntPtr Active,Focus,Capture,Menu,Move,Caret; public RECT Rect; }
 [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
 [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
 [DllImport("user32.dll")] public static extern bool GetGUIThreadInfo(uint tid, ref GUI info);
 [DllImport("user32.dll")] public static extern IntPtr GetAncestor(IntPtr h, uint flags);
 [DllImport("user32.dll")] public static extern bool IsWindow(IntPtr h);
 [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr value);
 [DllImport("user32.dll")] public static extern IntPtr GetThreadDpiAwarenessContext();
 [DllImport("user32.dll")] public static extern bool AreDpiAwarenessContextsEqual(IntPtr a, IntPtr b);
}
'@
function Fail([string]$Code, [string]$Message) { throw ($Code + ': ' + $Message) }
function Limited([string]$Value, [int]$Limit) {
 if ($null -eq $Value) { return '' }
 if ($Value.Length -gt $Limit) { $script:TextTruncated = $true; return $Value.Substring(0,$Limit) }
 return $Value
}
function Normalize([string]$Value) { return $Value.Replace("`r`n","`n").Replace("`r","`n") }
function Identity($Element) { return [string]::Join('.', $Element.GetRuntimeId()) }
function Assert-Window {
 if (-not [FileMasterUiaNative]::IsWindow($script:Hwnd)) { Fail 'stale_element' 'Window was destroyed' }
 [uint32]$pidValue = 0
 [void][FileMasterUiaNative]::GetWindowThreadProcessId($script:Hwnd, [ref]$pidValue)
 if ($pidValue -ne [uint32]$script:Request.processId) { Fail 'stale_element' 'Window process changed' }
 $process = [System.Diagnostics.Process]::GetProcessById([int]$pidValue)
 if ($process.StartTime.ToUniversalTime().ToFileTimeUtc().ToString() -ne [string]$script:Request.processStartedAt) { Fail 'stale_element' 'Window process lifetime changed' }
}
function Assert-Focus {
 Assert-Window
 if ([FileMasterUiaNative]::GetForegroundWindow() -ne $script:Hwnd) { Fail 'focus_changed' 'Foreground window changed' }
 [uint32]$pidValue = 0
 $tid = [FileMasterUiaNative]::GetWindowThreadProcessId($script:Hwnd,[ref]$pidValue)
 $info = New-Object FileMasterUiaNative+GUI
 $info.Size = [Runtime.InteropServices.Marshal]::SizeOf($info)
 if (-not [FileMasterUiaNative]::GetGUIThreadInfo($tid,[ref]$info)) { Fail 'permission_denied' 'Focus is not accessible' }
 if ($info.Focus.ToInt64().ToString() -ne [string]$script:Request.focusedHandle) { Fail 'focus_changed' 'Focused control changed' }
}
function Bounds($Rectangle) {
 $b=[ordered]@{x=$Rectangle.X;y=$Rectangle.Y;width=$Rectangle.Width;height=$Rectangle.Height}
 foreach($v in $b.Values) { if([double]::IsNaN($v)-or[double]::IsInfinity($v)) { return $null } }
 return $b
}
function Info($Element) {
 $current = $Element.Current
 $password = $current.IsPassword
 $patterns = @($Element.GetSupportedPatterns() | ForEach-Object { $_.ProgrammaticName })
 $rectangle = $current.BoundingRectangle
 $name = ''
 if (-not $password) { $name = Limited $current.Name 512 }
 $text = $null
 $readOnly = $null
 if (-not $password) {
  $pattern = $null
  if ($Element.TryGetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern,[ref]$pattern)) {
   $text = Limited $pattern.Current.Value $script:MaxText
   $readOnly = $pattern.Current.IsReadOnly
  } else {
   $pattern = $null
   if ($Element.TryGetCurrentPattern([System.Windows.Automation.TextPattern]::Pattern,[ref]$pattern)) {
    $text = $pattern.DocumentRange.GetText($script:MaxText + 1)
    $text = Limited $text $script:MaxText
   }
  }
 }
 return [ordered]@{
  runtimeId = Identity $Element; automationId = Limited $current.AutomationId 512
  role = $current.ControlType.ProgrammaticName; name = $name
  processId = $current.ProcessId; enabled = $current.IsEnabled
  visible = -not $current.IsOffscreen; password = $password; readOnly = $readOnly
  bounds = Bounds $rectangle
  patterns = $patterns; text=$text; textTruncated=$script:TextTruncated
 }
}
 $stage='request'
 $script:Request = $inputReader.ReadToEnd() | ConvertFrom-Json
 $script:Hwnd = [IntPtr]::new([int64]$script:Request.nativeHandle)
 $script:MaxText = 4096
 if ($null -ne $script:Request.maxTextLength) { $script:MaxText = [int]$script:Request.maxTextLength }
 if ($script:MaxText -lt 1 -or $script:MaxText -gt 65536) { Fail 'invalid_argument' 'Text bound invalid' }
 $script:TextTruncated = $false
 $stage='automation'
 [void][FileMasterUiaNative]::SetThreadDpiAwarenessContext([IntPtr]::new(-4))
 if (-not [FileMasterUiaNative]::AreDpiAwarenessContextsEqual([FileMasterUiaNative]::GetThreadDpiAwarenessContext(),[IntPtr]::new(-4))) { Fail 'unsupported' 'Physical-pixel DPI context unavailable' }
 Assert-Window
 $root = [System.Windows.Automation.AutomationElement]::FromHandle($script:Hwnd)
 if ($null -eq $root) { Fail 'unsupported' 'Window has no UI Automation provider' }
 $action = [string]$script:Request.action
 if ($action -eq 'focused_text') {
  Assert-Focus
  $element = [System.Windows.Automation.AutomationElement]::FocusedElement
  if ($null -eq $element) { Fail 'unsupported' 'No focused UI Automation element' }
  if ($element.Current.ProcessId -ne [int]$script:Request.processId) { Fail 'focus_changed' 'Focused element belongs to another process' }
  $ancestor = $element; $belongs = $false
  for ($i=0; $i -lt 64 -and $null -ne $ancestor; $i++) {
   if ($ancestor.Current.NativeWindowHandle -eq $script:Hwnd.ToInt64()) { $belongs=$true; break }
   $ancestor=[System.Windows.Automation.TreeWalker]::RawViewWalker.GetParent($ancestor)
  }
  if (-not $belongs) { Fail 'focus_changed' 'Focused element is not in expected window' }
  if ($element.Current.IsPassword) { Fail 'permission_denied' 'Password values are never read' }
  $info = Info $element
  if ($null -eq $info.text -or $script:TextTruncated) { Fail 'unsupported' 'Focused text is unavailable or exceeds the bound' }
  $result=[ordered]@{status='succeeded';result=$info}
 } elseif ($action -eq 'tree' -or $action -eq 'invoke' -or $action -eq 'set_value') {
  $maxNodes=500; $maxDepth=6
  if ($null -ne $script:Request.maxNodes) { $maxNodes=[int]$script:Request.maxNodes }
  if ($null -ne $script:Request.maxDepth) { $maxDepth=[int]$script:Request.maxDepth }
  if ($maxNodes -lt 1 -or $maxNodes -gt 2000 -or $maxDepth -lt 1 -or $maxDepth -gt 16) { Fail 'invalid_argument' 'Tree bounds invalid' }
  $nodes=New-Object 'System.Collections.Generic.List[object]'
  $queue=New-Object 'System.Collections.Generic.Queue[object]'
  $queue.Enqueue(@($root,0,$null))
  $matches=New-Object 'System.Collections.Generic.List[object]'
  $truncated=$false
  $totalText=0
  while ($queue.Count -gt 0 -and $nodes.Count -lt $maxNodes) {
   $item=$queue.Dequeue(); $element=$item[0]; $depth=[int]$item[1]; $parentId=$item[2]
   $info=Info $element; $info['depth']=$depth; $info['parentRuntimeId']=$parentId
   $nodes.Add($info)
   if ($null -ne $info.text) { $totalText += $info.text.Length }
   $totalText += $info.name.Length + $info.automationId.Length
   if ($action -ne 'tree' -and $info.runtimeId -eq [string]$script:Request.target.runtimeId) { $matches.Add($element) }
   if ($totalText -gt 262144) { $truncated=$true; break }
   $child=[System.Windows.Automation.TreeWalker]::RawViewWalker.GetFirstChild($element)
   if ($depth -ge $maxDepth -and $null -ne $child) { $truncated=$true; continue }
   while ($null -ne $child) {
    if ($queue.Count + $nodes.Count -ge $maxNodes) { $truncated=$true; break }
    $queue.Enqueue(@($child,($depth+1),$info.runtimeId))
    $child=[System.Windows.Automation.TreeWalker]::RawViewWalker.GetNextSibling($child)
   }
  }
  if ($queue.Count -gt 0) { $truncated=$true }
  if ($action -eq 'tree') {
   $useful = @($nodes | Where-Object { $_.depth -gt 0 -or $_.patterns.Count -gt 0 }).Count -gt 0
   if (-not $useful) { Fail 'unsupported' 'Provider exposes no usable controls or patterns' }
   $result=[ordered]@{status='succeeded';result=[ordered]@{nodes=@($nodes.ToArray());truncated=$truncated;textTruncated=$script:TextTruncated;coordinateSpace='physical_pixels'}}
  } else {
   if ($matches.Count -gt 1) { Fail 'ambiguous_element' 'Multiple runtime identities matched' }
   if ($matches.Count -eq 0) { Fail 'stale_element' 'Node is no longer present in the bounded fresh tree' }
   $target=$matches[0]; $current=Info $target; $expected=$script:Request.target
   foreach ($key in @('runtimeId','automationId','role','name','processId')) { if ([string]$current[$key] -cne [string]$expected.$key) { Fail 'stale_element' ('Node identity changed: '+$key) } }
   if ($current.password) { Fail 'permission_denied' 'Password controls cannot be read or modified' }
   if (-not $current.enabled -or -not $current.visible) { Fail 'stale_element' 'Node is disabled or offscreen' }
   if ($null -eq $current.bounds -or $null -eq $expected.bounds) { Fail 'unsupported' 'Node geometry unavailable' }
   foreach ($axis in @('x','y','width','height')) { if ([double]$current.bounds[$axis] -ne [double]$expected.bounds.$axis) { Fail 'stale_element' 'Node geometry changed' } }
   Assert-Focus
   if ($action -eq 'invoke') {
    $pattern=$null
    if (-not $target.TryGetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern,[ref]$pattern)) { Fail 'unsupported' 'InvokePattern unavailable' }
    $script:WriteAttempted = $true
    $pattern.Invoke()
    $result=[ordered]@{status='succeeded';result=[ordered]@{invoked=$true;verification='unverified'}}
   } else {
    $pattern=$null
    if (-not $target.TryGetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern,[ref]$pattern)) { Fail 'unsupported' 'ValuePattern unavailable' }
    if ($pattern.Current.IsReadOnly) { Fail 'permission_denied' 'ValuePattern is read-only' }
    $value=[string]$script:Request.value
    $script:WriteAttempted = $true
    $pattern.SetValue($value)
    $actual=$pattern.Current.Value
    if ((Normalize $actual) -cne (Normalize $value)) { Fail 'result_unknown' 'SetValue returned but readback differs' }
    $result=[ordered]@{status='succeeded';result=[ordered]@{valueReadbackMatches=$true;verification='verified'}}
   }
  }
 } else { Fail 'invalid_argument' 'Unknown helper action' }
 $outputWriter.Write(($result | ConvertTo-Json -Depth 20 -Compress))
 $outputWriter.Flush()
} catch {
 $message=$_.Exception.Message
 $code='unsupported'
 foreach ($candidate in @('invalid_argument','focus_changed','stale_element','ambiguous_element','permission_denied','result_unknown','unsupported')) { if ($message.StartsWith($candidate+':')) { $code=$candidate; break } }
 if ($script:WriteAttempted) { $code='result_unknown' }
 # Exception messages from third-party providers may include application data.
 $outputWriter.Write((@{status='failed';stage=$stage;error=@{code=$code;message=('UI Automation helper rejected the operation: '+$code)}} | ConvertTo-Json -Compress))
 $outputWriter.Flush()
 exit 1
}
