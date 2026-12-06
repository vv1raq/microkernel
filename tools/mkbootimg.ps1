<#
.SYNOPSIS
    Заменяет ядро в готовом Android boot.img на kernel.bin микрокернела.

.DESCRIPTION
    Заголовок, ramdisk и разметка страниц сохраняются. Для header v0-v2
    пересчитывается SHA1 id (kernel + ramdisk + second). Для v3/v4 подпись
    AVB не обновляется: перед прошивкой отключите верификацию
    (fastboot --disable-verity --disable-verification flash vbmeta ...).

.EXAMPLE
    .\tools\mkbootimg.ps1 -StockBoot stock-boot.img -Kernel kernel.bin -Out boot-sm6375.img
#>
param(
    [Parameter(Mandatory = $true)][string]$StockBoot,
    [Parameter(Mandatory = $true)][string]$Kernel,
    [string]$Out = 'boot-sm6375.img'
)

$b = [IO.File]::ReadAllBytes($StockBoot)
$k = [IO.File]::ReadAllBytes($Kernel)

function U32([byte[]]$a, [int]$o) { [BitConverter]::ToUInt32($a, $o) }
function Align([uint64]$v, [uint64]$p) { [uint64]([math]::Ceiling($v / $p) * $p) }

$magic = [Text.Encoding]::ASCII.GetString($b, 0, 8)
if ($magic -ne 'ANDROID!') { throw "Не Android boot image: '$magic'" }

$kernelSize = U32 $b 8
$headerVersion = U32 $b 40
if ($headerVersion -ge 3) {
    $headerSize = U32 $b 20
    $pageSize = 4096
} else {
    $pageSize = U32 $b 36
    $headerSize = $pageSize
}

$kernelOff = [int](Align $headerSize $pageSize)
$kernelArea = [int](Align $kernelSize $pageSize)
if ($k.Length -gt $kernelArea) {
    throw "Ядро не помещается: $($k.Length) > $kernelArea байт (запас только за счёт меньшего размера stock-ядра)"
}

$o = [byte[]]$b.Clone()
[Array]::Clear($o, $kernelOff, $kernelArea)
[Array]::Copy($k, 0, $o, $kernelOff, $k.Length)
[BitConverter]::GetBytes([uint32]$k.Length).CopyTo($o, 8)

if ($headerVersion -le 2) {
    # id[32] по смещению 576: SHA1(kernel || ramdisk || second) без паддинга
    $ramdiskSize = U32 $b 16
    $secondSize = U32 $b 24
    $ramdiskOff = $kernelOff + $kernelArea
    $ramdiskArea = [int](Align $ramdiskSize $pageSize)
    $secondOff = $ramdiskOff + $ramdiskArea
    $secondArea = [int](Align $secondSize $pageSize)

    $ms = New-Object IO.MemoryStream
    $ms.Write($k, 0, $k.Length)
    if ($ramdiskSize -gt 0) { $ms.Write($b, $ramdiskOff, [int]$ramdiskSize) }
    if ($secondSize -gt 0) { $ms.Write($b, $secondOff, [int]$secondSize) }
    $sha = [System.Security.Cryptography.SHA1]::Create()
    $hash = $sha.ComputeHash($ms.ToArray())
    [Array]::Copy($hash, 0, $o, 576)
    Write-Host ("header v{0}, page {1}, id пересчитан" -f $headerVersion, $pageSize)
} else {
    Write-Host ("header v{0}, подпись AVB не обновляется" -f $headerVersion)
}

[IO.File]::WriteAllBytes((Join-Path (Get-Location) $Out), $o)
Write-Host ("Записано: {0} ({1} байт), ядро {2} байт по смещению {3}" -f $Out, $o.Length, $k.Length, $kernelOff)
