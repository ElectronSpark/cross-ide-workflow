# 仅核准当前本机工作台显示的浏览器编号。不得将主凭据或会话令牌打印或导出。
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Runtime,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-f]{20}$')][string]$Code
)
$ErrorActionPreference = 'Stop'
$config = Get-Content -LiteralPath (Join-Path $Runtime 'config.json') -Encoding utf8 -Raw | ConvertFrom-Json
$port = [uint16]$config.port
if ($config.format -ne 1 -or $port -lt 1024 -or $config.access -notmatch '^[0-9a-f]{64}$') {
    throw '请指定本机有效的运行目录'
}
$base = "http://127.0.0.1:$port"
$headers = @{ 'X-Workflow-Access' = $config.access; Origin = $base }
$state = Invoke-RestMethod -Uri "$base/api/status" -Headers $headers -TimeoutSec 5 -MaximumRedirection 0
if ($state.baseline -ne $config.baseline -or $state.root -ne $config.root -or $state.mode -ne $config.mode) {
    throw '浏览器端点与本机工程不匹配'
}
$headers['X-Workflow-Token'] = $state.token
$body = @{ code = $Code } | ConvertTo-Json -Compress
Invoke-RestMethod -Uri "$base/api/approve-browser" -Headers $headers -ContentType 'application/json' -Method Post -Body $body -TimeoutSec 5 -MaximumRedirection 0 | Select-Object ok
