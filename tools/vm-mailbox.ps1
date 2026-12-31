# 虚拟机"邮箱"服务端：虚拟机主动来拉命令、回传输出。
# 宿主机侧用法：后台运行本脚本 -> 往 mailbox\cmd.txt 写一行命令 -> 读 mailbox\result.txt
param([int]$Port = 8099, [string]$Dir = 'D:\DoubaoWork\vhd-onekey-rs\mailbox')

New-Item -ItemType Directory -Force -Path $Dir | Out-Null
$cmdFile = Join-Path $Dir 'cmd.txt'
$resFile = Join-Path $Dir 'result.txt'
$logFile = Join-Path $Dir 'log.txt'

$listener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Any, $Port)
$listener.Start()
("[{0}] 监听 0.0.0.0:{1}" -f (Get-Date -f 'HH:mm:ss'), $Port) | Add-Content $logFile

while ($true) {
    $client = $listener.AcceptTcpClient()
    $stream = $client.GetStream()
    $reader = [System.IO.StreamReader]::new($stream, [System.Text.Encoding]::UTF8)
    $writer = [System.IO.StreamWriter]::new($stream, [System.Text.Encoding]::UTF8)
    $writer.AutoFlush = $true
    try {
        $req = $reader.ReadLine()
        if ($req -eq 'PING') {
            $cmd = ''
            if (Test-Path $cmdFile) {
                $cmd = (Get-Content $cmdFile -Raw -Encoding UTF8)
                if ($cmd) { $cmd = ($cmd -split "`r?`n")[0].Trim() }
            }
            if ([string]::IsNullOrWhiteSpace($cmd)) {
                $writer.WriteLine('WAIT')
            } else {
                $writer.WriteLine($cmd)
                $ans = $reader.ReadLine()
                if ($ans) {
                    $text = [System.Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($ans))
                    [System.IO.File]::WriteAllText($resFile, $text, [System.Text.Encoding]::UTF8)
                    ("[{0}] 执行: {1}" -f (Get-Date -f 'HH:mm:ss'), $cmd) | Add-Content $logFile
                    Remove-Item -LiteralPath $cmdFile -Force
                }
            }
        } else {
            $writer.WriteLine('WAIT')
        }
    } catch {
        ("[{0}] 异常: {1}" -f (Get-Date -f 'HH:mm:ss'), $_.Exception.Message) | Add-Content $logFile
    }
    $client.Close()
}