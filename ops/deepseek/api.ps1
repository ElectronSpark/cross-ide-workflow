#requires -Version 7.3
# KMOrchestrator #89. Noninteractive, per-project DSH composition. Never starts Desktop or Web.
[CmdletBinding()]
param(
    [ValidateSet('install','test','connect','status','disconnect','paid-probe','receipt')]
    [string]$Action='status',
    [string]$Operation,
    [switch]$ApprovePaidProbe
)
$ErrorActionPreference='Stop'
if (!$IsWindows) { throw 'This launcher requires Windows Desktop Harness.' }
$root=(Get-Item -LiteralPath "$PSScriptRoot/../..").FullName
$local=[Environment]::GetFolderPath('LocalApplicationData')
$base=Join-Path $local 'Workflow35'
$dir=Join-Path $base 'deepseek89'
$install=Join-Path $local 'Programs/DeepSeek Harness'
$exe=Join-Path $install 'DeepSeek Harness.exe'
$cli=Join-Path $install 'resources/runtime/cli/bin/dsh.cmd'
$binding=Join-Path $dir 'observer.dpapi'
$package=@('package.json','index.mjs','cordis.patch.yml','seat.mjs','delivery.mjs')
$files=@('probe.mjs','runtime.mjs','seat.mjs')
$actor=40089
$origin='http://127.0.0.1:17836'

function Assert-AdapterPath([string]$Path) {
    if ((Get-Item -LiteralPath $Path -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw 'Refusing a redirected private path.'
    }
}
function Assert-SourceMatch([string]$Folder,[string[]]$Names) {
    foreach ($n in $Names) {
        Assert-AdapterPath "$Folder/$n"
        if ((Get-FileHash -LiteralPath "$PSScriptRoot/$n").Hash -cne (Get-FileHash -LiteralPath "$Folder/$n").Hash) {
            throw 'Plugin version changed. Verify the source before reinstalling.'
        }
    }
}
function Invoke-HarnessApi([string]$Mode,[string]$SeatKey) {
    $p=[Diagnostics.ProcessStartInfo]::new($exe)
    $p.WorkingDirectory=$dir
    $p.UseShellExecute=$false
    $p.CreateNoWindow=$true
    $p.RedirectStandardInput=$true
    $p.RedirectStandardOutput=$true
    $p.RedirectStandardError=$true
    $p.Environment.Clear()
    foreach($k in 'WINDIR','SystemRoot','USERPROFILE','LOCALAPPDATA','APPDATA','TEMP','TMP','DSH_HOME','DSH_TELEMETRY_MODE') {
        $p.Environment[$k]=[Environment]::GetEnvironmentVariable($k)
    }
    $p.Environment['ELECTRON_RUN_AS_NODE']='1'
    foreach ($arg in '--expose-internals',"$dir/runtime.mjs",$Mode) { $p.ArgumentList.Add($arg) }
    if ($Mode -in 'paid','receipt') { $p.ArgumentList.Add($Operation) }
    $packet=@{seat=$SeatKey}
    if ($Mode -eq 'paid') {
        if (!$ApprovePaidProbe -or $Action -ne 'paid-probe') { throw 'No paid permission.' }
        $packet.permit=@{operation=$Operation;job=89;actor=$actor;project=$state.project;approved=$true
            version=$state.team.version;model='deepseek-v4-pro';expiresAt=[DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()+60000}
    }
    $proc=[Diagnostics.Process]::Start($p)
    try {
        $out=$proc.StandardOutput.ReadToEndAsync()
        $errors=$proc.StandardError.ReadToEndAsync()
        $proc.StandardInput.WriteLine(($packet|ConvertTo-Json -Depth 4 -Compress))
        $proc.StandardInput.Close()
        if (!$proc.WaitForExit(85000)) {
            $proc.Kill()
            throw 'Harness timeout. Check the private receipt. Do not resubmit.'
        }
        try { $answer=$out.Result|ConvertFrom-Json -Depth 8 } catch { throw 'Harness returned invalid output.' }
        if ($answer -isnot [pscustomobject]) { throw 'Invalid API response.' }
        if ($proc.ExitCode -ne 0 -or $answer.ok -isnot [bool] -or !$answer.ok) {
            $code=if ($answer.error -in 'unauthorized','quota','timeout','unbound','unavailable','scope_changed','not_approved','model_unavailable','sign_in_required','probe_reserved','mismatch') {$answer.error} else {'unconfirmed'}
            throw "Harness API failed ($code). No automatic retry."
        }
        if ($Mode -in 'paid','receipt') {
            if ($answer.operation -cne $Operation -or $answer.provider -cne 'deepseek-account' -or $answer.model -cne 'deepseek-v4-pro') { throw 'Unexpected provider receipt.' }
            foreach ($name in 'inputTokens','outputTokens','totalTokens') {
                if ($null -ne $answer.$name -and $answer.$name -isnot [long]) { throw 'Invalid usage.' }
            }
            return $answer|Select-Object ok,operation,provider,model,inputTokens,outputTokens,totalTokens,@{n='replay';e={$_.replay -eq $true}}
        }
        $names=@('km_capabilities','km_offline_check','km_status')
        $reported=if ($Mode -eq 'test') {$answer.tools} else {$answer.discovery.tools}
        if ((($reported|Sort-Object) -join ',') -cne ($names -join ',') -or !$answer.offline.ok -or !$answer.offline.simulated) { throw 'Wrong capabilities.' }
        if ($Mode -eq 'test') {
            if (!$answer.unloaded) {throw 'Unload failed.'}
            return @{ok=$true;tools=$names;unloaded=$true;offlineCheck=$true}
        }
        $v=$answer.status
        if ($v.actor -ne $actor -or $v.protocol -ne 1 -or $v.version -isnot [long] -or
            $v.pending -isnot [long] -or $v.paused -isnot [bool] -or !$v.ok) {throw 'Wrong observer.'}
        return @{ok=$true;tools=$names;access='observe';dispatch=$false;status=($v|Select-Object actor,protocol,version,paused,pending)}
    } finally { $proc.Dispose() }
}
function Update-Observer([string]$Op) {
    $headers=@{Origin=$origin;'X-Workflow-Access'=$cfg.access;'X-Workflow-Token'=$state.token}
    $body=@{op=$Op;actor=$actor}|ConvertTo-Json -Compress
    try {
        $reply=Invoke-RestMethod -Uri "$origin/api/seat" -NoProxy -MaximumRedirection 0 -TimeoutSec 15 -Method Post -Headers $headers -ContentType 'application/json' -Body $body
    } catch { throw 'Seat operation unconfirmed. Inspect the original before retrying.' }
    if ($reply.ok -ne $true) { throw 'Seat operation refused.' }
    if ($Op -eq 'observe') {
        if ($reply.seat -cnotmatch '^[0-9a-f]{64}$') { throw 'Invalid observer.' }
        return $reply.seat
    }
}
$saved=@{}
foreach ($k in 'DSH_HOME','DSH_TELEMETRY_MODE','npm_config_offline','npm_config_ignore_scripts','npm_config_update_notifier','PNPM_HOME','npm_config_store_dir','COREPACK_ENABLE_NETWORK') {
    $saved[$k]=[Environment]::GetEnvironmentVariable($k)
}
$lock=[Threading.Mutex]::new($false,'Local\KMOrchestrator-DeepSeek-40089')
$owned=$false
try {
try { $owned=$lock.WaitOne(0) } catch [Threading.AbandonedMutexException] { $owned=$true }
if (!$owned) { throw 'Another #89 operation is active.' }
$env:DSH_HOME=Join-Path $dir 'home'
$env:DSH_TELEMETRY_MODE='DISABLED'
Assert-AdapterPath $base
if ($Action -ne 'disconnect') {
    if ((& $cli --version) -cne '0.4.0-rc.1' -or $LASTEXITCODE) { throw 'Unsupported DSH build.' }
}
if ($Action -eq 'install' -and !(Test-Path -LiteralPath $dir)) {
    New-Item -ItemType Directory -Path $dir | Out-Null
    New-Item -ItemType Directory -Path "$dir/plugin","$dir/receipts" | Out-Null
    foreach($n in $package) { Copy-Item -LiteralPath "$PSScriptRoot/$n" -Destination "$dir/plugin" }
    foreach($n in $files) { Copy-Item -LiteralPath "$PSScriptRoot/$n" -Destination $dir }
    $env:npm_config_offline='true'
    $env:npm_config_ignore_scripts='true'
    $env:npm_config_update_notifier='false'
    $env:PNPM_HOME=Join-Path $dir 'pnpm'
    $env:npm_config_store_dir=Join-Path $dir 'pkg-store'
    $env:COREPACK_ENABLE_NETWORK='0'
    Push-Location -LiteralPath $dir
    try {
        & $cli plugin --profile km89 add --offline --ignore-scripts ./plugin | Out-Null
        if ($LASTEXITCODE) { throw 'Local plugin install failed.' }
    } finally { Pop-Location }
}
Assert-AdapterPath $dir
if ($Action -ne 'disconnect') {
    foreach ($part in 'plugin','home','receipts') { Assert-AdapterPath "$dir/$part" }
    Assert-SourceMatch "$dir/plugin" $package
    Assert-SourceMatch $dir $files
}
if ($Action -in 'install','test') {
    $tree=& $cli --profile km89 --dump-config 2>$null
    if ($LASTEXITCODE -or !($tree -match 'dsh-km-orchestrator')) { throw 'Missing local bundle.' }
    Invoke-HarnessApi 'test' | ConvertTo-Json -Compress -Depth 5
    return
}
if ($Action -in 'paid-probe','receipt' -and $Operation -cnotmatch '^[0-9a-f]{32}$') { throw 'Operation id required.' }
if ($Action -eq 'receipt') {
    Invoke-HarnessApi 'receipt' | ConvertTo-Json -Compress
    return
}
if ($Action -eq 'paid-probe' -and !$ApprovePaidProbe) {
    throw 'Provide a single approved 32-hex operation id and -ApprovePaidProbe.'
}
$cfg=Get-Content -LiteralPath "$base/live/config.json" -Raw -Encoding utf8|ConvertFrom-Json
if ($cfg.root -ne $root -or $cfg.mode -ne 'selfhost' -or $cfg.port -ne 17836) { throw 'Wrong project.' }
$headers=@{Origin=$origin;'X-Workflow-Access'=$cfg.access}
try { $state=Invoke-RestMethod -Uri "$origin/api/status" -Headers $headers -NoProxy -MaximumRedirection 0 -TimeoutSec 25 }
catch { throw 'Local operator API unavailable.' }
if ($state.root -ne $root -or $state.mode -ne 'selfhost' -or
    $state.project -ne 'workflow-35' -or ($state.items|Where-Object id -eq 89).title -cne '接入 DeepSeek Harness') {
    throw 'Wrong project, ticket or command audit.'
}
$bound=Test-Path -LiteralPath $binding
if ($bound) {
    Assert-AdapterPath $binding
    try {
        $secret=Get-Content -Raw -LiteralPath $binding|ConvertTo-SecureString
        $record=([Net.NetworkCredential]::new('',$secret)).Password|ConvertFrom-Json
    } catch {throw 'Invalid private observer binding.'}
    if ($record.root -ne $root -or $record.actor -ne $actor) { throw 'Wrong binding.' }
}
$current=$bound -and $record.epoch -ceq $state.team.gateway.epoch
if ($Action -eq 'disconnect') {
    if (!$bound) { throw 'No local binding. Remote revocation cannot be confirmed.' }
    if ($current) {
        $proof=@{Origin=$origin;'X-Workflow-Seat'=$record.seat}
        $body='{"area":"summary","body":{"protocol":1,"surface":"deepseek-harness.local","capability":"observe"}}'
        try { $reply=Invoke-RestMethod -Uri "$origin/api/team" -NoProxy -MaximumRedirection 0 -TimeoutSec 12 -Method Post -Headers $proof -ContentType 'application/json' -Body $body -SkipHttpErrorCheck -StatusCodeVariable code }
        catch { throw 'Cannot verify original observer.' }
        if ($code -eq 200 -and $reply.result.actor -eq $actor) { Update-Observer 'revoke' }
        elseif ($code -ne 403) {throw 'Cannot verify original observer.'}
    }
    if ($bound) { Remove-Item -LiteralPath $binding }
    Write-Output '{"ok":true,"connected":false}'
    return
}
if ($state.issue -or !$state.team.gateway.epoch -or !$state.team.command_center.audit.ok) { throw 'Check service health.' }
if (($state.team.inbox|ConvertTo-Json -Depth 60 -Compress) -match '\b40089\b') { throw 'Seat is already a business identity.' }
if ($Action -in 'connect','paid-probe' -and ($state.paused -or $state.busy -or $state.team.gateway.codex.pending)) {
    throw 'Host paused or busy.'
}
if (!$current) {
    if ($Action -ne 'connect') { throw 'Use connect after verifying the new host generation.' }
    $key=Update-Observer 'observe'
    try {
        $record=@{root=$root;epoch=$state.team.gateway.epoch;actor=$actor;seat=$key}
        $encoded=ConvertFrom-SecureString (ConvertTo-SecureString ($record|ConvertTo-Json -Compress) -AsPlainText -Force)
        $temp="$binding.$([Guid]::NewGuid().ToString('N'))"
        [IO.File]::WriteAllText($temp,$encoded)
        [IO.File]::Move($temp,$binding,$true)
    } catch { Update-Observer 'revoke';throw 'Cannot persist local observer.' }
}
$check=Invoke-HarnessApi 'status' $record.seat
if ($check.status.actor -ne $actor -or $check.status.protocol -ne 1 -or $check.status.version -ne $state.team.version) {
    throw 'Changed host or observer. Check before proceeding.'
}
if ($Action -eq 'paid-probe') { Invoke-HarnessApi 'paid' $record.seat|ConvertTo-Json -Depth 5 -Compress }
else { $check|ConvertTo-Json -Depth 5 -Compress }
} finally {
    foreach ($k in $saved.Keys) {
        if ($null -eq $saved[$k]) { [Environment]::SetEnvironmentVariable($k,[NullString]::Value) }
        else { [Environment]::SetEnvironmentVariable($k,$saved[$k]) }
    }
    if ($owned) { $lock.ReleaseMutex() }
    $lock.Dispose()
}
