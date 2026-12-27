#requires -Version 7.0
$ErrorActionPreference = 'Stop'
$installer = Join-Path $PSScriptRoot '../ops/antigravity/install.ps1'
$temp = (Get-Item -LiteralPath ([IO.Path]::GetTempPath())).FullName
$scratch = New-Item -ItemType Directory -Path (Join-Path $temp "workflow-ag-$([guid]::NewGuid())")
try {
    $root = Join-Path $scratch.FullName '中文 工程'
    $homeDir = Join-Path $scratch.FullName '试验运行区'
    $bridge = Join-Path $homeDir 'releases/4.0.1-ag/workflow-antigravity.exe'
    $live = Join-Path $homeDir 'live'
    New-Item -ItemType Directory -Path $root,$live,(Split-Path $bridge) | Out-Null
    New-Item -ItemType File -Path $bridge,(Join-Path $root 'GEMINI.md'),(Join-Path $root 'workflow-ag.cmd') | Out-Null
    $config = Join-Path $root '.agents/mcp_config.json'
    $skill = Join-Path $root '.agents/skills/workflow-connect/SKILL.md'
    $params = @{Root=$root; HomeDir=$homeDir}

    function Assert-WorkflowEntry {
        $entry = (Get-Content -LiteralPath $config -Raw | ConvertFrom-Json -AsHashtable).mcpServers.workflow_ag
        if ($entry.Count -ne 4 -or $entry.command -cne $bridge -or $entry.cwd -cne $root -or
            $entry.args.Count -ne 3 -or $entry.args[0] -cne '--runtime' -or
            $entry.args[1] -cne $live -or $entry.args[2] -cne 'stdio' -or
            ($entry.tools | ConvertTo-Json -Compress) -cne '{"workflow_connect":{"eager":true}}') {
            throw 'Expected the local stdio bridge with only workflow_connect eager'
        }
    }

    & $installer @params | Out-Null
    Assert-WorkflowEntry
    $first = (Get-FileHash -LiteralPath $config).Hash
    $skillHash = (Get-FileHash -LiteralPath $skill).Hash
    & $installer @params | Out-Null
    if ((Get-FileHash -LiteralPath $config).Hash -ne $first -or
        (Get-FileHash -LiteralPath $skill).Hash -ne $skillHash) { throw 'Repeat install changed files' }

    $legacy = [ordered]@{command=$bridge; args=@('--runtime',$live,'stdio'); cwd=$root}
    $doc = @{mcpServers=@{workflow_ag=$legacy; other=@{command='其他服务'; args=@('keep')}}}
    $doc | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $config
    # A customized Skill must prevent a partial upgrade of the server entry.
    $originalSkill = [IO.File]::ReadAllText($skill)
    $modifiedSkill = $originalSkill + 'user-supplied'
    [IO.File]::WriteAllText($skill,$modifiedSkill)
    $before = (Get-FileHash -LiteralPath $config).Hash
    try {
        & $installer @params | Out-Null
        throw 'Unexpected success'
    } catch {
        if ($_.Exception.Message -notlike 'Conflicting workflow-connect skill*') { throw }
    }
    if ([IO.File]::ReadAllText($skill) -cne $modifiedSkill -or (Get-FileHash -LiteralPath $config).Hash -ne $before) {
        throw 'Modified user configuration on conflicting Skill'
    }
    [IO.File]::WriteAllText($skill,$originalSkill)
    & $installer @params | Out-Null
    Assert-WorkflowEntry
    $other = (Get-Content -LiteralPath $config -Raw | ConvertFrom-Json -AsHashtable).mcpServers.other
    if ($other.command -cne '其他服务' -or $other.args.Count -ne 1 -or $other.args[0] -cne 'keep') {
        throw 'Upgrade changed unrelated service'
    }

    foreach ($conflict in 'command','custom') {
        $legacy.command = $bridge
        $legacy[$conflict] = 'user-supplied'
        $doc | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $config
        $before = (Get-FileHash -LiteralPath $config).Hash
        try { & $installer @params | Out-Null }
        catch {
            if ($_.Exception.Message -notlike '*workflow_ag*') { throw }
            if ((Get-FileHash -LiteralPath $config).Hash -ne $before) { throw "Overwrote $conflict" }
            continue
        }
        throw "Accepted conflicting $conflict"
    }
    'PASS: Antigravity project install, repeat, upgrade and conflicts'
} finally {
    $target = Get-Item -LiteralPath $scratch.FullName -Force
    if ($target.FullName -ceq $scratch.FullName -and !$target.LinkType -and
        $target.Parent.FullName -eq [IO.Path]::TrimEndingDirectorySeparator($temp)) {
        Remove-Item -LiteralPath $target.FullName -Recurse -Force
    }
}
