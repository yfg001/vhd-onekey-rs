# 给 exe 写入自校验值（VHDXTOOL-INTEGRITY-V1# 槽内的 32 字节 SHA-256）。
#
# 原理：把槽内 32 字节先清零，再对整个文件算 SHA-256，把结果写回槽里。
# 程序运行时读自身 → 定位槽 → 清零 → 重算 → 比对，不一致就提示"文件已被修改"。
#
# 顺序很重要：先编译 → 再签名（signtool 会改文件）→ 最后打校验。
# 之后不要再碰这个文件（改资源、加壳、UPX 压缩都会让校验失效）。
#
# 用法：
#   powershell.exe -ExecutionPolicy Bypass -File .\tools\mark-integrity.ps1 -Path .\dist\isotools\vhd1k.exe
#   powershell.exe -ExecutionPolicy Bypass -File .\tools\mark-integrity.ps1 -Path .\dist\isotools\*.exe -Verify
param(
    [Parameter(Mandatory = $true)][string[]]$Path,
    [switch]$Verify
)

$ErrorActionPreference = 'Stop'
$marker = [System.Text.Encoding]::ASCII.GetBytes('VHDXTOOL-INTEGRITY-V1#')

function Find-Marker([byte[]]$data) {
    $limit = $data.Length - $marker.Length
    for ($i = 0; $i -le $limit; $i++) {
        if ($data[$i] -ne $marker[0]) { continue }
        $ok = $true
        for ($j = 1; $j -lt $marker.Length; $j++) {
            if ($data[$i + $j] -ne $marker[$j]) { $ok = $false; break }
        }
        if ($ok) { return $i }
    }
    return -1
}

foreach ($p in $Path) {
    foreach ($file in (Resolve-Path -Path $p)) {
        $full = $file.Path
        $data = [IO.File]::ReadAllBytes($full)
        $pos = Find-Marker $data
        if ($pos -lt 0) {
            Write-Host ("[跳过] {0}：没有校验槽（构建时未链接 integrity 模块）" -f $full) -ForegroundColor Yellow
            continue
        }
        $start = $pos + $marker.Length
        if ($start + 32 -gt $data.Length) {
            Write-Host ("[跳过] {0}：校验槽不完整" -f $full) -ForegroundColor Yellow
            continue
        }

        $stored = New-Object byte[] 32
        [Array]::Copy($data, $start, $stored, 0, 32)

        $buf = [byte[]]$data.Clone()
        for ($i = 0; $i -lt 32; $i++) { $buf[$start + $i] = 0 }
        $sha = [System.Security.Cryptography.SHA256]::Create()
        $hash = $sha.ComputeHash($buf)
        $sha.Dispose()
        $actual = ($hash | ForEach-Object { $_.ToString('x2') }) -join ''

        if ($Verify) {
            $have = ($stored | ForEach-Object { $_.ToString('x2') }) -join ''
            if ($have -eq ('0' * 64)) {
                Write-Host ("[未打标记] {0}" -f $full) -ForegroundColor Yellow
            }
            elseif ($have -eq $actual) {
                Write-Host ("[校验通过] {0}`n            {1}" -f $full, $actual) -ForegroundColor Green
            }
            else {
                Write-Host ("[校验失败] {0}`n  文件内: {1}`n  实际算: {2}" -f $full, $have, $actual) -ForegroundColor Red
            }
            continue
        }

        [Array]::Copy($hash, 0, $data, $start, 32)
        [IO.File]::WriteAllBytes($full, $data)
        Write-Host ("[已写入] {0}`n         SHA-256 {1}" -f $full, $actual) -ForegroundColor Green
    }
}