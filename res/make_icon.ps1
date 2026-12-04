# 生成 app.ico：纯色扁平图标，没有渐变和阴影。小尺寸用 32 位 BMP，256 用 PNG。
#   -Style chevron  纯色圆角方块 + 白色线条双箭头（»）
#   -Style gauge    纯色圆角方块 + 白色仪表盘
#   -Style glyph    没有底色，只有纯色实心双三角
#   -Preview x.png  只输出三种样式的对比图
# pwsh -File make_icon.ps1 -Style chevron
param(
  [string]$Out,
  [ValidateSet('chevron', 'gauge', 'glyph')][string]$Style = 'chevron',
  [string]$Preview
)
Add-Type -AssemblyName System.Drawing
if (-not $Out) { $Out = Join-Path $PSScriptRoot 'app.ico' }

$Accent = [System.Drawing.Color]::FromArgb(255, 99, 102, 241)   # #6366F1
$White = [System.Drawing.Color]::White

function New-RoundPath([float]$x, [float]$y, [float]$s, [float]$r) {
  $d = 2 * $r
  $p = New-Object System.Drawing.Drawing2D.GraphicsPath
  $p.AddArc($x, $y, $d, $d, 180, 90)
  $p.AddArc($x + $s - $d, $y, $d, $d, 270, 90)
  $p.AddArc($x + $s - $d, $y + $s - $d, $d, $d, 0, 90)
  $p.AddArc($x, $y + $s - $d, $d, $d, 90, 90)
  $p.CloseFigure()
  return $p
}

function New-RoundPen([System.Drawing.Color]$c, [float]$w) {
  $pen = New-Object System.Drawing.Pen($c, $w)
  $pen.StartCap = [System.Drawing.Drawing2D.LineCap]::Round
  $pen.EndCap = [System.Drawing.Drawing2D.LineCap]::Round
  $pen.LineJoin = [System.Drawing.Drawing2D.LineJoin]::Round
  return $pen
}

function Pt([float]$x, [float]$y) { New-Object System.Drawing.PointF($x, $y) }

function New-IconBitmap([int]$n, [string]$style) {
  $bmp = New-Object System.Drawing.Bitmap $n, $n, ([System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
  $g = [System.Drawing.Graphics]::FromImage($bmp)
  $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
  $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
  $g.Clear([System.Drawing.Color]::Transparent)
  $cx = $n / 2.0; $cy = $n / 2.0

  if ($style -ne 'glyph') {
    # 纯色圆角方块底
    $m = [math]::Max(0.5, $n * 0.04); $s = $n - 2 * $m
    $bg = New-RoundPath $m $m $s ($s * 0.24)
    $g.FillPath((New-Object System.Drawing.SolidBrush($Accent)), $bg)
  }

  switch ($style) {
    'chevron' {
      # 两个线条向右箭头「»」
      $pen = New-RoundPen $White ([math]::Max(1.6, $n * 0.10))
      $h = $n * 0.36; $w = $n * 0.17; $gap = $n * 0.18
      $x1 = $cx - ($gap + $w) / 2
      foreach ($x in @($x1, ($x1 + $gap))) {
        $g.DrawLines($pen, [System.Drawing.PointF[]]@((Pt $x ($cy - $h / 2)), (Pt ($x + $w) $cy), (Pt $x ($cy + $h / 2))))
      }
    }
    'gauge' {
      # 仪表盘：一段 240° 的弧 + 指向右上的指针 + 中心圆点
      $pen = New-RoundPen $White ([math]::Max(1.5, $n * 0.09))
      $gy = $n * 0.56; $R = $n * 0.27
      $g.DrawArc($pen, [float]($cx - $R), [float]($gy - $R), [float](2 * $R), [float](2 * $R), 150, 240)
      $a = 310 * [math]::PI / 180; $L = $R * 0.78
      $g.DrawLine($pen, (Pt $cx $gy), (Pt ($cx + $L * [math]::Cos($a)) ($gy + $L * [math]::Sin($a))))
      $hub = [math]::Max(1.2, $n * 0.07)
      $g.FillEllipse((New-Object System.Drawing.SolidBrush($White)), [float]($cx - $hub), [float]($gy - $hub), [float](2 * $hub), [float](2 * $hub))
    }
    'glyph' {
      # 没有底色：两个圆角实心三角
      $brush = New-Object System.Drawing.SolidBrush($Accent)
      $edge = New-RoundPen $Accent ([math]::Max(1.0, $n * 0.06))
      $th = $n * 0.60; $tw = $n * 0.36; $gap = $n * 0.03
      $x0 = $cx - ($tw * 2 + $gap) / 2 + $n * 0.01
      foreach ($x in @($x0, ($x0 + $tw + $gap))) {
        $pts = [System.Drawing.PointF[]]@((Pt $x ($cy - $th / 2)), (Pt ($x + $tw) $cy), (Pt $x ($cy + $th / 2)))
        $g.FillPolygon($brush, $pts)
        $g.DrawPolygon($edge, $pts)
      }
    }
  }
  $g.Dispose()
  return $bmp
}

# 预览
if ($Preview) {
  $styles = @(@('chevron', 'A  线条双箭头'), @('gauge', 'B  仪表盘'), @('glyph', 'C  无底色双三角'))
  $colW = 220; $W = $colW * $styles.Count; $H = 330
  $img = New-Object System.Drawing.Bitmap $W, $H
  $g = [System.Drawing.Graphics]::FromImage($img)
  $g.TextRenderingHint = [System.Drawing.Text.TextRenderingHint]::AntiAliasGridFit
  $g.Clear([System.Drawing.Color]::White)
  $font = New-Object System.Drawing.Font('Microsoft YaHei UI', 11)
  $ink = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(255, 40, 40, 40))
  $dark = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(255, 32, 32, 32))
  $light = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(255, 238, 238, 238))
  for ($i = 0; $i -lt $styles.Count; $i++) {
    $st = $styles[$i][0]; $x = $i * $colW
    $g.DrawString($styles[$i][1], $font, $ink, [float]($x + 16), [float]10)
    $big = New-IconBitmap 128 $st; $g.DrawImage($big, $x + 46, 44, 128, 128); $big.Dispose()
    # 深浅背景下的实际大小，附 16 px 放大图
    foreach ($row in @(@(190, $dark), @(256, $light))) {
      $y = $row[0]
      $g.FillRectangle($row[1], $x + 10, $y, $colW - 20, 58)
      $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::NearestNeighbor
      $px = $x + 22
      foreach ($n in 32, 24, 16) {
        $b = New-IconBitmap $n $st
        $g.DrawImage($b, [int]$px, [int]($y + 29 - $n / 2), $n, $n)
        $px += $n + 14
        if ($n -eq 16) { $g.DrawImage($b, [int]$px, [int]($y + 5), 48, 48) }
        $b.Dispose()
      }
    }
  }
  $g.Dispose()
  $img.Save($Preview, [System.Drawing.Imaging.ImageFormat]::Png)
  $img.Dispose()
  "wrote $Preview"
  return
}

# 写入 ico
function Get-BmpEntry([System.Drawing.Bitmap]$bmp) {
  $n = $bmp.Width
  $ms = New-Object System.IO.MemoryStream
  $bw = New-Object System.IO.BinaryWriter($ms)
  $maskRow = [int]([math]::Ceiling($n / 32.0) * 4)
  $bw.Write([int]40); $bw.Write([int]$n); $bw.Write([int]($n * 2)); $bw.Write([int16]1); $bw.Write([int16]32)
  $bw.Write([int]0); $bw.Write([int]($n * $n * 4 + $maskRow * $n)); $bw.Write([int]0); $bw.Write([int]0); $bw.Write([int]0); $bw.Write([int]0)
  for ($y = $n - 1; $y -ge 0; $y--) {
    for ($x = 0; $x -lt $n; $x++) {
      $c = $bmp.GetPixel($x, $y)
      $bw.Write([byte]$c.B); $bw.Write([byte]$c.G); $bw.Write([byte]$c.R); $bw.Write([byte]$c.A)
    }
  }
  $bw.Write((New-Object byte[] ($maskRow * $n)))
  $bw.Flush()
  return $ms.ToArray()
}

$sizes = 16, 20, 24, 32, 40, 48, 64, 256
$entries = foreach ($n in $sizes) {
  $bmp = New-IconBitmap $n $Style
  if ($n -eq 256) {
    $ms = New-Object System.IO.MemoryStream
    $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
    $data = $ms.ToArray()
  } else {
    $data = Get-BmpEntry $bmp
  }
  $bmp.Dispose()
  [pscustomobject]@{ Size = $n; Data = $data }
}

$fs = [System.IO.File]::Create($Out)
$bw = New-Object System.IO.BinaryWriter($fs)
$bw.Write([int16]0); $bw.Write([int16]1); $bw.Write([int16]$entries.Count)
$offset = 6 + 16 * $entries.Count
foreach ($e in $entries) {
  $dim = if ($e.Size -ge 256) { 0 } else { $e.Size }
  $bw.Write([byte]$dim); $bw.Write([byte]$dim); $bw.Write([byte]0); $bw.Write([byte]0)
  $bw.Write([int16]1); $bw.Write([int16]32); $bw.Write([int]$e.Data.Length); $bw.Write([int]$offset)
  $offset += $e.Data.Length
}
foreach ($e in $entries) { $bw.Write([byte[]]$e.Data) }
$bw.Close()
"wrote $Out ($((Get-Item $Out).Length) bytes, style $Style, sizes $($sizes -join ','))"
