param(
    [string]$Source = 'D:\DoubaoWork\vhd-onekey-rs\dist\isotools',
    [string]$Out    = 'D:\DoubaoWork\vhd-onekey-rs\dist\vhd1k-tools.iso',
    [string]$Label  = 'VHD1K',
    [switch]$Udf
)
$ErrorActionPreference = 'Stop'

Add-Type -TypeDefinition @"
using System;
using System.IO;
using System.Runtime.InteropServices;
using System.Runtime.InteropServices.ComTypes;

public static class IsoStreamSaver
{
    public static long Save(object comObject, string path)
    {
        Guid iid = new Guid("0000000C-0000-0000-C000-000000000046");
        IntPtr pUnk = Marshal.GetIUnknownForObject(comObject);
        IntPtr pStream = IntPtr.Zero;
        Marshal.QueryInterface(pUnk, ref iid, out pStream);
        IStream stream = (IStream)Marshal.GetTypedObjectForIUnknown(pStream, typeof(IStream));
        long total = 0;
        byte[] buffer = new byte[2048];
        IntPtr readPtr = Marshal.AllocHGlobal(4);
        FileStream fs = new FileStream(path, FileMode.Create, FileAccess.Write);
        try
        {
            while (true)
            {
                stream.Read(buffer, buffer.Length, readPtr);
                int n = Marshal.ReadInt32(readPtr);
                if (n <= 0) break;
                fs.Write(buffer, 0, n);
                total += n;
            }
        }
        finally
        {
            fs.Close();
            Marshal.FreeHGlobal(readPtr);
            Marshal.Release(pStream);
            Marshal.Release(pUnk);
        }
        return total;
    }
}
"@

$fsi = New-Object -ComObject IMAPI2FS.MsftFileSystemImage
if ($Udf) {
    # ISO9660/Joliet 单个文件上限 2GB，放大镜像必须用 UDF
    $fsi.FileSystemsToCreate = 4
} else {
    $fsi.FileSystemsToCreate = 3
}
$fsi.VolumeName = $Label
# 默认按 CD 容量限制（700MB），放系统镜像必须放开，4,000,000 块 x 2048 = 约 7.6GB
$fsi.FreeMediaBlocks = 4000000

# 打包前把日志挡在外面：ISO 里绝不能带 操作日志.log / 错误日志.log
# （2026-12-21 用户反馈：最近几版 ISO 里都残留着旧的日志内容）
# 做法是先把 $Source 里的非日志文件复制到临时目录，再用临时目录建镜像；
# 这样既不用改调用方，也不会因为“删源目录文件”把本机调试日志弄丢。
$logNames = @('操作日志.log', '错误日志.log')
$stage = Join-Path ([System.IO.Path]::GetTempPath()) ('vhd1k-iso-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $stage -Force | Out-Null
$img = $null
try {
    Get-ChildItem -LiteralPath $Source -File |
        Where-Object { $logNames -notcontains $_.Name } |
        ForEach-Object { Copy-Item -LiteralPath $_.FullName -Destination $stage -Force }
    Get-ChildItem -LiteralPath $Source -Directory |
        ForEach-Object { Copy-Item -LiteralPath $_.FullName -Destination $stage -Recurse -Force }
    Write-Host ("staged (logs excluded): " + $stage)
    $fsi.Root.AddTree($stage, $false)
    $img = $fsi.CreateResultImage()
    Write-Host ("image blocks: " + $img.TotalBlocks + " x " + $img.BlockSize)
    $n = [IsoStreamSaver]::Save($img.ImageStream, $Out)
    Write-Host ("written: " + $n + " bytes -> " + $Out)
}
finally {
    # IMAPI 走的是 COM，AddTree 过的文件在对象释放前一直被它占着；
    # 不先松手，删临时目录会报“文件正被另一进程使用”（2026-12-21 踩过）。
    $img = $null
    $fsi = $null
    [System.GC]::Collect()
    [System.GC]::WaitForPendingFinalizers()
    if (Test-Path -LiteralPath $stage) {
        try {
            Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction Stop
        }
        catch {
            Write-Host ("warn: 临时目录没清掉，可手工删除 " + $stage)
        }
    }
}