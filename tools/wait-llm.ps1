$ok = $false
for ($i = 0; $i -lt 36; $i++) {
    try {
        $r = Invoke-WebRequest -Uri 'http://127.0.0.1:8081/health' -TimeoutSec 3 -UseBasicParsing
        if ($r.StatusCode -eq 200) { $ok = $true; break }
    } catch {}
    Start-Sleep 5
}
if ($ok) { Write-Output 'LLM healthy' } else { Write-Output 'LLM NOT ready after 3 min' }
