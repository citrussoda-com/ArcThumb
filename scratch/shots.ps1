$ErrorActionPreference='Continue'; $ProgressPreference='SilentlyContinue'
Add-Type -AssemblyName System.Windows.Forms,System.Drawing
Add-Type @'
using System;using System.Runtime.InteropServices;
public class W{[DllImport("user32.dll")]public static extern bool SetForegroundWindow(IntPtr h);
[DllImport("user32.dll")]public static extern bool SetCursorPos(int x,int y);
[DllImport("user32.dll")]public static extern bool MoveWindow(IntPtr h,int x,int y,int w,int b,bool r);
[DllImport("dwmapi.dll")]public static extern int DwmGetWindowAttribute(IntPtr h,int a,out R r,int n);
public struct R{public int a,b,c,d;}}
'@
try{ Set-DisplayResolution -Width 1920 -Height 1080 -Force }catch{ Write-Host "res: $_" }
Invoke-WebRequest https://github.com/citrussoda-com/ArcThumb/releases/download/v1.0.0/ArcThumb-Setup.exe -OutFile C:\setup.exe
Start-Process C:\setup.exe '/VERYSILENT /ALLUSERS /SUPPRESSMSGBOXES /NORESTART' -Wait
Write-Host "## installed: $(Test-Path "$env:ProgramFiles\ArcThumb")"
$t='HKCU:\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize'; New-Item $t -Force|Out-Null
Set-ItemProperty $t AppsUseLightTheme 0 -Type DWord; Set-ItemProperty $t SystemUsesLightTheme 0 -Type DWord
$adv='HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced'
Set-ItemProperty $adv IconsOnly 0 -Type DWord; Set-ItemProperty $adv ShowPreviewHandlers 1 -Type DWord; Set-ItemProperty $adv HideFileExt 0 -Type DWord
$P='C:\Photos'; $F='C:\Albums'; New-Item -ItemType Directory $P,$F -Force|Out-Null
Copy-Item scratch\s\* $P
Get-ChildItem scratch\s|?{$_.BaseName -ne 'Travel photos'}|%{ New-Item -ItemType Directory "$F\$($_.BaseName)" -Force|Out-Null; Copy-Item $_.FullName "$F\$($_.BaseName)" }
Get-Process explorer|Stop-Process -Force; Start-Sleep 6
$sh=New-Object -ComObject Shell.Application
function Shot($n,$h){ $r=New-Object W+R;[void][W]::DwmGetWindowAttribute($h,9,[ref]$r,16)
  $b=New-Object Drawing.Bitmap ($r.c-$r.a),($r.d-$r.b);$g=[Drawing.Graphics]::FromImage($b);$g.CopyFromScreen($r.a,$r.b,0,0,$b.Size)
  $m=New-Object IO.MemoryStream;$b.Save($m,[Drawing.Imaging.ImageFormat]::Png);$x=[Convert]::ToBase64String($m.ToArray())
  for($i=0;$i -lt $x.Length;$i+=4000){ Write-Host "@@$n@@$($x.Substring($i,[Math]::Min(4000,$x.Length-$i)))" }; Write-Host "## $n $($b.Size)" }
function View($name,$target,$size,$w,$h){
  & explorer.exe $target; Start-Sleep 5
  $x=@($sh.Windows())|select -Last 1; $script:hw=[IntPtr]$x.HWND
  [void][W]::MoveWindow($hw,40,40,$w,$h,$true);[void][W]::SetForegroundWindow($hw)
  $x.Document.CurrentViewMode=1; $x.Document.IconSize=$size; [void][W]::SetCursorPos(1800,900); Start-Sleep 7 }
function Bye(){ @($sh.Windows())|%{$_.Quit()}; Start-Sleep 1 }
foreach($s in ,192){ View "f$s" $F $s 916 640; Shot "folders-$s" $hw; Bye }
$k='HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\Modules\GlobalSettings'
New-Item "$k\DetailsContainer" -Force|Out-Null
Set-ItemProperty "$k\DetailsContainer" DetailsContainer ([byte[]](1,0,0,0,1,0,0,0)) -Type Binary
Get-Process explorer|Stop-Process -Force; Start-Sleep 6; $sh=New-Object -ComObject Shell.Application
View 'p' $P 96 1096 600
[Windows.Forms.SendKeys]::SendWait('%p'); Start-Sleep 3
$x=@($sh.Windows())|select -Last 1; $it=$x.Document.Folder.ParseName('Travel photos.zip'); $x.Document.SelectItem($it,29)
Start-Sleep 7; Shot 'pane-a' $hw; Bye
exit 0
