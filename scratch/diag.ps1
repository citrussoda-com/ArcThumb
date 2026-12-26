$ErrorActionPreference='Continue'
Add-Type -AssemblyName System.Windows.Forms,System.Drawing
Add-Type @'
using System;using System.Runtime.InteropServices;
public class W{[DllImport("user32.dll")]public static extern bool SetForegroundWindow(IntPtr h);
[DllImport("user32.dll")]public static extern bool SetCursorPos(int x,int y);
[DllImport("user32.dll")]public static extern void mouse_event(uint f,uint x,uint y,uint d,UIntPtr e);
[DllImport("user32.dll")]public static extern bool MoveWindow(IntPtr h,int x,int y,int w,int b,bool r);
[DllImport("user32.dll")]public static extern bool GetWindowRect(IntPtr h,out R r);
[DllImport("user32.dll")]public static extern IntPtr GetForegroundWindow();
public struct R{public int a,b,c,d;}}
'@
$exe="$PWD\target\debug\arcthumb-config.exe"
$iid='{E357FCCD-A995-4576-B01F-234630154E96}'; $o='{A7C0DE00-1111-4222-8333-44445555AAAA}'
function Shot($n){ $r=New-Object W+R;[void][W]::GetWindowRect($h,[ref]$r)
  $b=New-Object Drawing.Bitmap ($r.c-$r.a),($r.d-$r.b);$g=[Drawing.Graphics]::FromImage($b);$g.CopyFromScreen($r.a,$r.b,0,0,$b.Size)
  $m=New-Object IO.MemoryStream;$b.Save($m,[Drawing.Imaging.ImageFormat]::Png);$x=[Convert]::ToBase64String($m.ToArray())
  for($i=0;$i -lt $x.Length;$i+=4000){ Write-Host "@@$n@@$($x.Substring($i,[Math]::Min(4000,$x.Length-$i)))" } }
function Click($x,$y){ $r=New-Object W+R;[void][W]::GetWindowRect($h,[ref]$r); [void][W]::SetCursorPos($r.a+$x,$r.b+$y);Start-Sleep -m 200;[W]::mouse_event(2,0,0,0,[UIntPtr]::Zero);[W]::mouse_event(4,0,0,0,[UIntPtr]::Zero);Start-Sleep 2 }

Set-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize' AppsUseLightTheme 0 -Type DWord
& $exe --install --scope user | Out-Null; Start-Sleep 2
New-Item 'HKCU:\Software\ArcThumb' -Force|Out-Null
$env:ARCTHUMB_FAKE_VERSION='99.0.0'
Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes
foreach($l in 'ja','en'){
  Set-ItemProperty 'HKCU:\Software\ArcThumb' Language $l
  $p=Start-Process $exe -PassThru; Start-Sleep 6
  $w=[Windows.Automation.AutomationElement]::RootElement.FindAll('Children',[Windows.Automation.Condition]::TrueCondition)|?{$_.Current.ProcessId -eq $p.Id -and $_.Current.Name -like 'ArcThumb *'}|select -First 1
  $script:h=[IntPtr]$w.Current.NativeWindowHandle; Write-Host "## $($w.Current.Name)"
  [void][W]::MoveWindow($h,20,10,536,670,$true);[void][W]::SetForegroundWindow($h); Start-Sleep 1
  Shot "files-$l"; Click 460 75; Shot "diag-$l"
  Stop-Process $p -EA 0; Start-Sleep 1
}
exit 0
