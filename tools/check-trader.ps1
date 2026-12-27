try {
    $r = Invoke-WebRequest -Uri 'http://127.0.0.1:8081/health' -TimeoutSec 3 -UseBasicParsing
    Write-Output ('llm: HTTP ' + $r.StatusCode)
} catch {
    Write-Output 'llm: не отвечает'
}
$p = Get-Process traderd -ErrorAction SilentlyContinue
if ($p) { Write-Output ('traderd: запущен, PID ' + ($p.Id -join ', ')) } else { Write-Output 'traderd: не запущен' }
