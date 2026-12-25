# Prints the notifications that Windows keeps for this app id. Can also remove them, or click the
# one on the screen. For window.mjs. Windows only draws them if the app was started outside a
# packaged app, such as from a normal terminal.
param([string]$Id, [switch]$Clear, [switch]$Click)
[void][Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime]
$history = [Windows.UI.Notifications.ToastNotificationManager]::History
if ($Clear) { $history.Clear($Id); return }
$lines = @(foreach ($one in $history.GetHistory($Id)) {
    ($one.Content.GetElementsByTagName('text') | ForEach-Object { $_.InnerText }) -join '|'
})
$lines
if (-not ($Click -and $lines)) { return }
$words = $lines[0].Split('|')[0]
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
Add-Type -Namespace Aria -Name Notices -MemberDefinition @'
[DllImport("user32.dll", CharSet = CharSet.Unicode)]
public static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string type, IntPtr title);
'@
$automation = [Windows.Automation.AutomationElement]
$notice = [Windows.Automation.PropertyCondition]::new($automation::AutomationIdProperty, 'NormalToastView')
foreach ($try in 1..15) {
    $window = [IntPtr]::Zero
    while ($true) {
        $window = [Aria.Notices]::FindWindowEx([IntPtr]::Zero, $window, 'Windows.UI.Core.CoreWindow', [IntPtr]::Zero)
        if ($window -eq [IntPtr]::Zero) { break }
        foreach ($found in $automation::FromHandle($window).FindAll('Descendants', $notice)) {
            if (-not $found.Current.Name.Contains($words)) { continue }
            $found.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
            'clicked'
            return
        }
    }
    Start-Sleep -Milliseconds 200
}
'not on the screen'
