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
$t='HKCU:\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize'; New-Item $t -Force|Out-Null
Set-ItemProperty $t AppsUseLightTheme 0 -Type DWord; Set-ItemProperty $t SystemUsesLightTheme 0 -Type DWord
$adv='HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced'
Set-ItemProperty $adv IconsOnly 0 -Type DWord; Set-ItemProperty $adv ShowPreviewHandlers 1 -Type DWord; Set-ItemProperty $adv HideFileExt 0 -Type DWord
$P='C:\Photos'; $F='C:\Albums'; $M='C:\Mixed'; New-Item -ItemType Directory $P,$F,$M,C:\w -Force|Out-Null
$n=0
foreach($s in 'Travel photos.zip','Cars.zip','Flowers.7z','Lights.zip','Fjord.tar','Workspace.7z'){ $n++
  $d="C:\w\$n"; New-Item -ItemType Directory $d -Force|Out-Null; & "$env:SystemRoot\System32\tar.exe" -xf "scratch\s\$s" -C $d
  Get-ChildItem $d -File|%{ $_.LastWriteTime=Get-Date }
  $z="$P\photos_0$n.zip"; Compress-Archive "$d\*" $z
  $a=('Travel','Cars','Flowers','Lights','Fjord','Workspace')[$n-1]; New-Item -ItemType Directory "$F\$a" -Force|Out-Null; Copy-Item $z "$F\$a"
  if($n -in 2,3,5){ Copy-Item $z $M; Copy-Item (Get-ChildItem $d -File|select -First 1).FullName "$M\photos_0$n.jpg" } }
Get-ChildItem $P,$M|%{ Write-Host "## $($_.FullName) $($_.Length)" }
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
function Restart(){ Get-Process explorer|Stop-Process -Force; Start-Sleep 1; Remove-Item "$env:LOCALAPPDATA\Microsoft\Windows\Explorer\thumbcache*" -Force -EA SilentlyContinue; Start-Sleep 5; $script:sh=New-Object -ComObject Shell.Application }
View 'b' $P 192 916 640; Shot 'before' $hw; Bye
Invoke-WebRequest https://github.com/citrussoda-com/ArcThumb/releases/download/v1.0.0/ArcThumb-Setup.exe -OutFile C:\setup.exe
Start-Process C:\setup.exe '/VERYSILENT /ALLUSERS /SUPPRESSMSGBOXES /NORESTART' -Wait
Write-Host "## installed: $(Test-Path "$env:ProgramFiles\ArcThumb")"
Restart
View 'a' $P 192 916 640; Shot 'after' $hw; Bye
View 'f' $F 192 916 640; Shot 'folders' $hw; Bye
New-Item HKCU:\Software\ArcThumb -Force|Out-Null; Set-ItemProperty HKCU:\Software\ArcThumb OverlayBorder 1 -Type DWord; Set-ItemProperty HKCU:\Software\ArcThumb OverlayLabel 1 -Type DWord
Restart
View 'm' $M 192 916 640; Shot 'overlay' $hw; Bye
Set-ItemProperty HKCU:\Software\ArcThumb OverlayBorder 0; Set-ItemProperty HKCU:\Software\ArcThumb OverlayLabel 0; Restart
$k='HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\Modules\GlobalSettings'
New-Item "$k\DetailsContainer" -Force|Out-Null
Set-ItemProperty "$k\DetailsContainer" DetailsContainer ([byte[]](1,0,0,0,1,0,0,0)) -Type Binary
Restart
View 'p' $P 144 1200 680
[Windows.Forms.SendKeys]::SendWait('%p'); Start-Sleep 3
$x=@($sh.Windows())|select -Last 1; $it=$x.Document.Folder.ParseName('photos_01.zip'); $x.Document.SelectItem($it,29)
Start-Sleep 7; Shot 'pane' $hw; Bye
exit 0
