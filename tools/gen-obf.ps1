# 生成 obf_data.rs：把敏感字符串以 XOR(0x5B) 后的字节数组形式写进源码，
# 这样二进制里不会出现明文（直接写 "abc" 会被 const fn 参数留在 .rdata）。
# 用法：powershell.exe -ExecutionPolicy Bypass -File .\tools\gen-obf.ps1
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$out = Join-Path $root 'crates\vhd-core\src\obf_data.rs'
$key = 0x5B
# KEY 版本标记（审查报告 R-10）：obf.rs 里有一份同样的 KEY_VERSION，
# 运行时会用 KEY 解下面的标记串，解出 'VHD1K' 才算两边一致。
$keyVersion = 1
$marker = 'VHD1K'

$items = [ordered]@{
    'REG_SUBKEY' = 'SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management'
    'REG_VALUE'  = 'PagingFiles'
    'DISKPART_EXE' = 'diskpart.exe'
}

$sb = [System.Text.StringBuilder]::new()
[void]$sb.AppendLine('// 本文件由 tools\gen-obf.ps1 生成，请勿手改（改脚本后重新生成）。')
[void]$sb.AppendLine('// 字符串以 XOR(KEY) 存放，运行时由 crate::obf::d(&ARR) 还原。')
[void]$sb.AppendLine()
[void]$sb.AppendLine('#![allow(dead_code)]')
[void]$sb.AppendLine()
foreach ($k in $items.Keys) {
    $bytes = [System.Text.Encoding]::UTF8.GetBytes($items[$k])
    $enc = foreach ($b in $bytes) { $b -bxor $key }
    [void]$sb.AppendLine("/// ``$($items[$k])``")
    [void]$sb.AppendLine("pub const $k" + ": [u8; $($bytes.Length)] = [")
    $line = '   '
    foreach ($e in $enc) {
        $piece = " 0x{0:x2}," -f $e
        if (($line.Length + $piece.Length) -gt 96) { [void]$sb.AppendLine($line); $line = '   ' }
        $line += $piece
    }
    [void]$sb.AppendLine($line)
    [void]$sb.AppendLine('];')
    [void]$sb.AppendLine()
}

# KEY 版本标记：必须放在最后（供 crate::obf::key_ok() 校验 KEY 是否一致）
[void]$sb.AppendLine('/// KEY 版本（审查报告 R-10）：必须与 `crate::obf::KEY_VERSION` 相同。')
[void]$sb.AppendLine("pub const KEY_VERSION: u8 = $keyVersion;")
[void]$sb.AppendLine()
[void]$sb.AppendLine("/// ``$marker``：用同一 KEY 编码的固定标记，运行时可判断生成脚本与 obf.rs 的 KEY 是否一致。")
$mbytes = [System.Text.Encoding]::UTF8.GetBytes($marker)
$menc = foreach ($b in $mbytes) { $b -bxor $key }
$mline = '   '
foreach ($e in $menc) { $mline += (" 0x{0:x2}," -f $e) }
[void]$sb.AppendLine("pub const KEY_MARKER: [u8; $($mbytes.Length)] = [")
[void]$sb.AppendLine($mline)
[void]$sb.AppendLine('];')
[void]$sb.AppendLine()
[IO.File]::WriteAllText($out, $sb.ToString(), (New-Object System.Text.UTF8Encoding($false)))
Write-Host "已生成 $out"