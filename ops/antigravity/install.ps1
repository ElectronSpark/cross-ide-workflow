#requires -Version 7.0
# Install workspace discovery files only. No login, trust, policy or global MCP changes.
[CmdletBinding()]
param(
    [string] $Root = (Join-Path $PSScriptRoot '../..'),
    [string] $HomeDir = (Join-Path $env:USERPROFILE 'AppData/Local/Workflow35')
)
$ErrorActionPreference = 'Stop'
$Root = (Get-Item -LiteralPath $Root).FullName
$HomeDir = (Get-Item -LiteralPath $HomeDir).FullName
$Bridge = (Get-Item -LiteralPath (Join-Path $HomeDir 'releases/4.0.1-ag/workflow-antigravity.exe')).FullName
$Runtime = (Get-Item -LiteralPath (Join-Path $HomeDir 'live')).FullName
foreach ($f in 'GEMINI.md','workflow-ag.cmd') {
    if (!(Test-Path -LiteralPath (Join-Path $Root $f) -PathType Leaf)) { throw 'Missing project entry' }
}
$legacy = [ordered]@{command=$Bridge; args=@('--runtime',$Runtime,'stdio'); cwd=$Root}
# Load only the handshake up front. Other tools remain discoverable on demand.
$server = $legacy + [ordered]@{tools=@{workflow_connect=@{eager=$true}}}
$skillText = [IO.File]::ReadAllText((Join-Path $PSScriptRoot 'skills/workflow-connect/SKILL.md'))
foreach ($part in '.agents','.agents/skills','.agents/skills/workflow-connect') {
    $item = Join-Path $Root $part
    if (!(Test-Path -LiteralPath $item)) { New-Item -ItemType Directory -Path $item | Out-Null }
    $dir = Get-Item -LiteralPath $item -Force
    if (!$dir.PSIsContainer -or $dir.LinkType) { throw "Unsafe workspace directory $part" }
}
$config = Join-Path $Root '.agents/mcp_config.json'
$skill = Join-Path $Root '.agents/skills/workflow-connect/SKILL.md'
foreach ($file in $config,$skill) {
    if ((Test-Path -LiteralPath $file) -and (Get-Item -Force -LiteralPath $file).LinkType) {
        throw 'Refusing linked integration file'
    }
}
$existing = Test-Path -LiteralPath $config
$raw = if ($existing) { [IO.File]::ReadAllText($config) } else { '{}' }
$doc = ConvertFrom-Json -InputObject $raw -AsHashtable -Depth 64 -ErrorAction Stop
if ($doc -isnot [System.Collections.IDictionary]) { throw 'Invalid project MCP document' }
if (!$doc.Contains('mcpServers')) { $doc['mcpServers'] = [ordered]@{} }
$servers = $doc['mcpServers']
if ($servers -isnot [System.Collections.IDictionary]) { throw 'Invalid project MCP server list' }
$updateServer = !$servers.Contains('workflow_ag')
if (!$updateServer) {
    $record = ConvertTo-Json -InputObject $servers['workflow_ag'] -Depth 64 -Compress
    $updateServer = $record -ceq ($legacy|ConvertTo-Json -Depth 10 -Compress)
    if (!$updateServer -and $record -cne ($server|ConvertTo-Json -Depth 10 -Compress)) {
        throw 'Conflicting workflow_ag entry. No settings replaced.'
    }
}
function Write-DiscoveryFile([string]$Path,[string]$Content,[bool]$Replace,[string]$Original) {
    $tmp = Join-Path (Split-Path $Path) ([guid]::NewGuid().ToString()+'.tmp')
    try {
        [IO.File]::WriteAllText($tmp,$Content,[Text.UTF8Encoding]::new($false))
        if ($Replace -and [IO.File]::ReadAllText($Path) -cne $Original) { throw 'Concurrent configuration update' }
        [IO.File]::Move($tmp,$Path,$Replace)
    } finally {
        if ([IO.File]::Exists($tmp)) { [IO.File]::Delete($tmp) }
    }
}
$hasSkill = Test-Path -LiteralPath $skill
$oldSkill = if ($hasSkill) { [IO.File]::ReadAllText($skill) } else { '' }
$normalized = $oldSkill.Replace("`r`n","`n")
if ($hasSkill -and $normalized -cne $skillText.Replace("`r`n","`n")) {
    # Only upgrade the unmodified Skill shipped with the first S4b adapter.
    $sha = [Security.Cryptography.SHA256]::Create()
    try { $digest = [BitConverter]::ToString($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($normalized))).Replace('-','') }
    finally { $sha.Dispose() }
    if ($digest -ne '3afcc16a92cebce9c4a52ad1e4e291b9f837b24d03ce76fd8499a5b33e1580ca') {
        throw 'Conflicting workflow-connect skill'
    }
}
if ($updateServer) {
    $servers['workflow_ag'] = $server
    $output = ConvertTo-Json -InputObject $doc -Depth 70 -WarningAction Stop
    Write-DiscoveryFile $config $output $existing $raw
}
if (!$hasSkill -or $oldSkill -cne $skillText) {
    Write-DiscoveryFile $skill $skillText $hasSkill $oldSkill
}
'Ready: project MCP workflow_ag and workflow-connect skill'
