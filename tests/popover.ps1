# Says whether the popover of the Aria with this process id is on the screen. For window.mjs.
param([int]$Id)
Add-Type -Namespace Aria -Name Windows -MemberDefinition @'
[DllImport("user32.dll", CharSet = CharSet.Unicode)]
public static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string type, string title);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr window);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr window, out uint id);
'@
$window = [IntPtr]::Zero
while ($true) {
    $window = [Aria.Windows]::FindWindowEx([IntPtr]::Zero, $window, 'Tauri Window', 'Aria')
    if ($window -eq [IntPtr]::Zero) { 'no popover'; break }
    $owner = 0
    [void][Aria.Windows]::GetWindowThreadProcessId($window, [ref]$owner)
    if ($owner -eq $Id) {
        if ([Aria.Windows]::IsWindowVisible($window)) { 'visible' } else { 'hidden' }
        break
    }
}
