# Regenerates derived logo assets from assets/logo.png (the original, transparent PNG).
# Outputs (all under assets/):
#   logo-256.png    256x256 transparent PNG for in-app display (new-tab page, settings About)
#   logo-64.rgba    raw 64x64 RGBA bytes for the tao window icon
#   rustbrave.ico   multi-size PNG-compressed icon, embedded into the exes by build.rs
# Run from anywhere:  pwsh tools/make-assets.ps1
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

$root = Split-Path $PSScriptRoot -Parent
$assets = Join-Path $root 'assets'
$srcPath = Join-Path $assets 'logo.png'
if (-not (Test-Path $srcPath)) { throw "source logo not found: $srcPath" }

$img = [System.Drawing.Bitmap]::new($srcPath)
"source: $($img.Width)x$($img.Height)"

# --- content bounding box (sampled every 4 px; pad below absorbs the coarseness) ---
$minX = $img.Width; $minY = $img.Height; $maxX = -1; $maxY = -1
for ($y = 0; $y -lt $img.Height; $y += 4) {
    for ($x = 0; $x -lt $img.Width; $x += 4) {
        if ($img.GetPixel($x, $y).A -gt 8) {
            if ($x -lt $minX) { $minX = $x }
            if ($x -gt $maxX) { $maxX = $x }
            if ($y -lt $minY) { $minY = $y }
            if ($y -gt $maxY) { $maxY = $y }
        }
    }
}
if ($maxX -lt 0) { throw 'no opaque content found in source logo' }
$pad = [int]([math]::Max($maxX - $minX, $maxY - $minY) * 0.06)
$cropX = [math]::Max(0, $minX - $pad); $cropY = [math]::Max(0, $minY - $pad)
$cropW = [math]::Min($img.Width - $cropX, ($maxX - $minX) + 2 * $pad + 1)
$cropH = [math]::Min($img.Height - $cropY, ($maxY - $minY) + 2 * $pad + 1)
"content bbox: x=$minX y=$minY w=$($maxX - $minX + 1) h=$($maxY - $minY + 1); crop: x=$cropX y=$cropY w=$cropW h=$cropH"

# --- square master (transparent padding) ---
$side = [math]::Max($cropW, $cropH)
$master = [System.Drawing.Bitmap]::new($side, $side, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
$g = [System.Drawing.Graphics]::FromImage($master)
$g.Clear([System.Drawing.Color]::Transparent)
$dx = [int](($side - $cropW) / 2); $dy = [int](($side - $cropH) / 2)
$srcRect = [System.Drawing.Rectangle]::new($cropX, $cropY, $cropW, $cropH)
$dstRect = [System.Drawing.Rectangle]::new($dx, $dy, $cropW, $cropH)
$g.DrawImage($img, $dstRect, $srcRect, [System.Drawing.GraphicsUnit]::Pixel)
$g.Dispose()
$img.Dispose()
"master: ${side}x${side}"

function Resize-Bmp($srcBmp, $size) {
    $dst = [System.Drawing.Bitmap]::new($size, $size, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $gg = [System.Drawing.Graphics]::FromImage($dst)
    $gg.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
    $gg.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::HighQuality
    $gg.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
    $gg.Clear([System.Drawing.Color]::Transparent)
    $gg.DrawImage($srcBmp, 0, 0, $size, $size)
    $gg.Dispose()
    return $dst
}

function Bmp-ToPngBytes($bmp) {
    $ms = New-Object System.IO.MemoryStream
    $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
    $bytes = $ms.ToArray()
    $ms.Dispose()
    return ,$bytes   # unary comma: stop PowerShell unrolling the byte[]
}

# --- logo-256.png (in-app display) ---
$b256 = Resize-Bmp $master 256
$png256 = Join-Path $assets 'logo-256.png'
$b256.Save($png256, [System.Drawing.Imaging.ImageFormat]::Png)
"logo-256.png: $((Get-Item $png256).Length) bytes"
$b256.Dispose()

# --- logo-64.rgba (tao window icon) ---
$b64 = Resize-Bmp $master 64
$rgba = New-Object byte[] (64 * 64 * 4)
for ($y = 0; $y -lt 64; $y++) {
    for ($x = 0; $x -lt 64; $x++) {
        $p = $b64.GetPixel($x, $y)
        $i = ($y * 64 + $x) * 4
        $rgba[$i] = $p.R; $rgba[$i + 1] = $p.G; $rgba[$i + 2] = $p.B; $rgba[$i + 3] = $p.A
    }
}
$b64.Dispose()
$rgbaPath = Join-Path $assets 'logo-64.rgba'
[System.IO.File]::WriteAllBytes($rgbaPath, $rgba)
"logo-64.rgba: $($rgba.Length) bytes"

# --- rustbrave.ico (multi-size, PNG-compressed) ---
$sizes = @(256, 128, 64, 48, 32, 24, 16)
$blobs = @{}
foreach ($s in $sizes) {
    $rb = Resize-Bmp $master $s
    $blobs[$s] = Bmp-ToPngBytes $rb
    $rb.Dispose()
}
$ms = New-Object System.IO.MemoryStream
$bw = New-Object System.IO.BinaryWriter($ms)
$bw.Write([uint16]0)               # reserved
$bw.Write([uint16]1)               # type: icon
$bw.Write([uint16]$sizes.Count)    # entry count
$offset = 6 + 16 * $sizes.Count
foreach ($s in $sizes) {
    $blob = $blobs[$s]
    $dim = if ($s -ge 256) { [byte]0 } else { [byte]$s }
    $bw.Write($dim)                 # width  (0 = 256)
    $bw.Write($dim)                 # height (0 = 256)
    $bw.Write([byte]0)              # color count
    $bw.Write([byte]0)              # reserved
    $bw.Write([uint16]1)            # planes
    $bw.Write([uint16]32)           # bits per pixel
    $bw.Write([uint32]$blob.Length) # bytes in resource
    $bw.Write([uint32]$offset)      # image offset
    $offset += $blob.Length
}
foreach ($s in $sizes) { $bw.Write([byte[]]$blobs[$s]) }
$bw.Flush()
$icoPath = Join-Path $assets 'rustbrave.ico'
[System.IO.File]::WriteAllBytes($icoPath, $ms.ToArray())
$ms.Dispose(); $bw.Dispose()
"rustbrave.ico: $((Get-Item $icoPath).Length) bytes ($($sizes.Count) sizes)"

$master.Dispose()
"done."
