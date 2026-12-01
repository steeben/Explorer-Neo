# Explorer Neo's splash (Stephen's patch): the app icon rising in over a soft glow of its blue-purple, and the name sliding in beside
# it, the glow breathing (every frame differs: the animated WebP keeps them all). Makes crates/rf-app/assets/splash.webp (2x, 30 frames a second, the update splash) and splash.gif (1x, 15 frames a second,
# Setup.exe's splash). Needs ffmpeg on the PATH and the 512 px icon that
# `cargo test -p rf-app --lib make_app_icon -- --ignored` leaves in the temp folder.
$ErrorActionPreference = 'Stop'
$root = Resolve-Path (Join-Path $PSScriptRoot '..\..')
$assets = Join-Path $root 'crates\rf-app\assets'
$icon = Join-Path $env:TEMP 'explorer-neo-icon-512.png'
if (-not (Test-Path $icon)) { throw "no ${icon}: run the make_app_icon test first" }
$font = 'C\:/Windows/Fonts/segoeuib.ttf'
$work = Join-Path $env:TEMP 'explorer-neo-splash.mkv'

$graph = @"
color=c=0x0B0B10:s=1040x600:d=3.6:r=30,format=rgba[bg];
[1:v]scale=300:300,format=rgba,split[ic][gl];
[gl]scale=380:380,pad=640:640:130:130:color=0x00000000,geq=r=99:g=102:b=241:a='alpha(X\,Y)*(0.50+0.12*sin(2*PI*T/1.8))',gblur=sigma=48,fade=t=in:st=0.15:d=0.9:alpha=1[glow];
[ic]fade=t=in:st=0:d=0.55:alpha=1[icf];
[bg][glow]overlay=x=-80:y=-20:shortest=1:format=rgb[a];
[a][icf]overlay=x=90:y='150+26*pow(1-min(t/0.6\,1)\,2)':shortest=1:format=rgb[b];
[b]drawtext=fontfile='$font':text='Explorer Neo':fontsize=84:fontcolor=white:x='430+46*pow(1-min(max(t-0.25\,0)/0.6\,1)\,2)':y=(h-text_h)/2-8:alpha='min(max((t-0.25)/0.6\,0)\,1)'[out]
"@ -replace "`r?`n", ''

# (every step lossless: the frames are composited in RGB and kept as they are, and the WebP is written without loss)
& ffmpeg -v error -y -f lavfi -i "nullsrc=s=16x16:d=3.6" -loop 1 -t 3.6 -i $icon -filter_complex $graph -map '[out]' -c:v ffv1 -pix_fmt bgr0 -r 30 $work
if ($LASTEXITCODE -ne 0) { throw 'ffmpeg (frames) failed' }
& ffmpeg -v error -y -ss 0.1 -i $work -c:v libwebp_anim -lossless 1 -compression_level 6 -pix_fmt bgra -loop 0 (Join-Path $assets 'splash.webp')
if ($LASTEXITCODE -ne 0) { throw 'ffmpeg (webp) failed' }
& ffmpeg -v error -y -i $work -vf 'fps=15,scale=520:300:flags=lanczos,split[a][b];[a]palettegen=stats_mode=single[p];[b][p]paletteuse=new=1:dither=sierra2_4a' -loop 0 (Join-Path $assets 'splash.gif')
if ($LASTEXITCODE -ne 0) { throw 'ffmpeg (gif) failed' }
Remove-Item $work
Write-Host "splash.webp and splash.gif written to $assets"
