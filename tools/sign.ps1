# 代码签名（可选）。没有证书时会直接提示，不会中断流程。
#
# 为什么要签名：
#   1. SmartScreen / 杀软信誉——未签名的、会调 bcdedit/diskpart 的新程序非常容易被拦；
#   2. 用户右键属性里能看到"数字签名"页，信任成本低很多；
#   3. 证书被吊销后签名失效，但文件本身仍可校验（自校验槽是独立的一套）。
#
# 注意顺序：编译 → 本脚本签名 → mark-integrity.ps1 打校验。
#         签名会改文件，先打校验再签名会让校验永远失败。
#
# 用法（pfx 文件）：
#   powershell.exe -ExecutionPolicy Bypass -File .\tools\sign.ps1 `
#       -Path .\dist\isotools\vhd1k.exe,.\dist\isotools\vhd1k-gui.exe `
#       -Pfx D:\certs\yfg001.pfx -Password '你的密码'
#
# 用法（证书已在当前用户证书库）：
#   ... -File .\tools\sign.ps1 -Path ... -Thumbprint 4A1B2C...
#
# 时间戳服务器：优先 digicert，失败自动换 Sectigo；都失败仍会完成签名（只是没时间戳，
# 证书过期后签名会被判无效）。
param(
    [Parameter(Mandatory = $true)][string[]]$Path,
    [string]$Pfx,
    [string]$Password,
    [string]$Thumbprint,
    [string]$Description = 'VHD(X) Tool',
    [string]$Url = 'https://yfg001.example'
)

$ErrorActionPreference = 'Stop'

function Find-SignTool {
    $kits = 'C:\Program Files (x86)\Windows Kits\10\bin'
    if (Test-Path $kits) {
        $cand = Get-ChildItem -Path $kits -Directory |
            Where-Object { $_.Name -match '^\d+\.\d+\.\d+\.\d+$' } |
            Sort-Object { [version]$_.Name } -Descending
        foreach ($d in $cand) {
            $exe = Join-Path $d.FullName 'x64\signtool.exe'
            if (Test-Path $exe) { return $exe }
        }
    }
    $cmd = Get-Command signtool.exe -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    return $null
}

$signtool = Find-SignTool
if (-not $signtool) {
    Write-Host '未找到 signtool.exe（需要安装 Windows SDK），已跳过签名。' -ForegroundColor Yellow
    exit 0
}
if (-not $Pfx -and -not $Thumbprint) {
    Write-Host '没有提供 -Pfx 或 -Thumbprint，已跳过签名。' -ForegroundColor Yellow
    Write-Host '提示：签名需要你自己购买/申请代码签名证书（OV 或 EV），本工具不附带证书。'
    exit 0
}

$servers = @('http://timestamp.digicert.com', 'http://timestamp.sectigo.com')

foreach ($p in $Path) {
    foreach ($file in (Resolve-Path -Path $p)) {
        $full = $file.Path
        $signed = $false
        foreach ($ts in $servers) {
            $args = @('sign', '/fd', 'sha256', '/td', 'sha256', '/tr', $ts, '/d', $Description, '/du', $Url)
            if ($Pfx) { $args += @('/f', $Pfx, '/p', $Password) }
            else { $args += @('/sha1', $Thumbprint) }
            $args += $full
            & $signtool @args
            if ($LASTEXITCODE -eq 0) {
                Write-Host ("[已签名] {0}  时间戳 {1}" -f $full, $ts) -ForegroundColor Green
                $signed = $true
                break
            }
            Write-Host ("签名失败（{0}），换下一个时间戳服务器…" -f $ts) -ForegroundColor Yellow
        }
        if (-not $signed) {
            Write-Host ("[失败] {0} 未完成签名" -f $full) -ForegroundColor Red
        }
    }
}