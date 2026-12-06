$ErrorActionPreference = 'Stop'
$testRoot = [System.IO.Path]::GetFullPath($PSScriptRoot)
$repoRoot = [System.IO.Path]::GetFullPath((Join-Path $testRoot '..\..'))
$baseCommit = '068dc5b4d718b3807ead97488fb566524dc215df'
$testedHead = (& git -C $repoRoot rev-parse HEAD 2>$null | Out-String).Trim()
$headExit = $LASTEXITCODE
if ($headExit -ne 0 -or $testedHead -notmatch '^[0-9a-f]{40}$') { throw 'Could not resolve the tested Git head.' }
$baseIsAncestor = & git -C $repoRoot merge-base --is-ancestor $baseCommit $testedHead 2>$null
$baseAncestorExit = $LASTEXITCODE
if ($baseAncestorExit -ne 0) { throw 'The required main base is not an ancestor of the tested head.' }

$runId = [Guid]::NewGuid().ToString('N')
$project = "lv6-e2e-$runId"
$image = "localvault-issue6-e2e:$runId"
$runsRoot = [System.IO.Path]::GetFullPath((Join-Path $testRoot '.runs'))
$runRoot = [System.IO.Path]::GetFullPath((Join-Path $runsRoot $runId))
$contextRoot = Join-Path $runRoot 'context'
$sourceRoot = Join-Path $runRoot 'source'
$evidencePath = Join-Path $repoRoot 'docs\issue-6-docker-e2e-evidence.json'
$separator = [System.IO.Path]::DirectorySeparatorChar
if (-not $runRoot.StartsWith($runsRoot + $separator, [System.StringComparison]::OrdinalIgnoreCase)) {
    throw 'Generated run directory escaped the dedicated issue #6 tests path.'
}
if (Test-Path -LiteralPath $runRoot) { throw 'Generated run directory already exists.' }

$oldEnvironment = @{}
foreach ($name in @('LV6_E2E_CONTEXT', 'LV6_E2E_SOURCE', 'LV6_E2E_IMAGE', 'LOCALVAULT_ROOT')) {
    $oldEnvironment[$name] = Get-Item -LiteralPath "Env:$name" -ErrorAction SilentlyContinue
}
$commands = [ordered]@{
    host = '.\tests\issue_6_docker_e2e\run.ps1'
    build = "docker compose --project-name $project --file compose.yaml build --quiet"
    run = "docker compose --project-name $project --file compose.yaml run --rm --no-deps issue6-e2e"
    down = "docker compose --project-name $project --file compose.yaml down --remove-orphans --rmi local --volumes"
    inspect_containers = "docker ps --quiet --all --filter label=com.docker.compose.project=$project"
    inspect_networks = "docker network ls --quiet --filter label=com.docker.compose.project=$project"
    inspect_volumes = "docker volume ls --quiet --filter label=com.docker.compose.project=$project"
}
$fixtureCreateOutput = @()
$fixtureCreateExit = $null
$buildOutput = @()
$runOutput = @()
$downOutput = @()
$dockerVersionOutput = @()
$composeVersionOutput = @()
$buildExit = $null
$runExit = $null
$downExit = $null
$containerInspectExit = $null
$networkInspectExit = $null
$volumeInspectExit = $null
$remainingContainers = @()
$remainingNetworks = @()
$remainingVolumes = @()
$createdVolumes = @()
$createdVolumeInspectExit = $null
$hostSourceUnchanged = $false
$containerSummary = $null
$failure = $null
$cleanupVerified = $false
$runDirectoryRemoved = $false

$env:LV6_E2E_CONTEXT = $contextRoot.Replace('\','/')
$env:LV6_E2E_SOURCE = $sourceRoot.Replace('\','/')
$env:LV6_E2E_IMAGE = $image
$env:LOCALVAULT_ROOT = '/e2e/workspace/vault'

function ConvertTo-SafeText([object[]]$Lines, [string]$RunRoot, [string]$RepoRoot, [string]$UserHome) {
    $value = ($Lines | ForEach-Object { [string]$_ }) -join "`n"
    foreach ($replacement in @(
        @($RunRoot, '<GENERATED_E2E_ROOT>'),
        @($RepoRoot, '<WORKTREE>'),
        @($UserHome, '<USER_HOME>')
    )) {
        if ($replacement[0]) { $value = $value.Replace([string]$replacement[0], [string]$replacement[1]) }
    }
    return $value.Trim()
}

try {
    New-Item -ItemType Directory -Path $sourceRoot,$contextRoot -Force | Out-Null
    $fixtureHelper = Join-Path $testRoot 'fixture_data.py'
    $fixtureCreateOutput = @(& python $fixtureHelper --create $runRoot 2>&1)
    $fixtureCreateExit = $LASTEXITCODE
    if ($fixtureCreateExit -ne 0) { throw 'Generated fixture creation failed.' }
    $beforeFingerprint = (& python $fixtureHelper --fingerprint $sourceRoot 2>&1 | Out-String).Trim()
    if ($LASTEXITCODE -ne 0) { throw 'Generated source fingerprinting failed before Docker run.' }

    Copy-Item -LiteralPath (Join-Path $repoRoot 'pyproject.toml') -Destination $contextRoot
    Copy-Item -LiteralPath (Join-Path $repoRoot 'src') -Destination $contextRoot -Recurse
    Copy-Item -LiteralPath (Join-Path $testRoot 'driver.py'),(Join-Path $testRoot 'fixture_data.py'),(Join-Path $testRoot 'Dockerfile') -Destination $contextRoot

    Push-Location $testRoot
    try {
        $buildOutput = @(& docker compose --project-name $project --file compose.yaml build --quiet 2>&1)
        $buildExit = $LASTEXITCODE
        if ($buildExit -ne 0) { throw 'Docker Compose image build failed.' }
        $runOutput = @(& docker compose --project-name $project --file compose.yaml run --rm --no-deps issue6-e2e 2>&1)
        $runExit = $LASTEXITCODE
        $jsonLine = @($runOutput | ForEach-Object { [string]$_ } | Where-Object { $_.TrimStart().StartsWith('{') } | Select-Object -Last 1)
        if ($jsonLine.Count -eq 1) { $containerSummary = $jsonLine[0] | ConvertFrom-Json }
        if ($runExit -ne 0 -or -not $containerSummary) { throw 'Docker Compose issue #6 integration run failed.' }
        if ($containerSummary.exit_statuses.driver -ne 0) { throw 'Issue #6 container driver did not report success.' }

        $createdVolumes = @(& docker volume ls --quiet --filter "label=com.docker.compose.project=$project" 2>&1 | Where-Object { [string]$_ -match '\S' })
        $createdVolumeInspectExit = $LASTEXITCODE
        if ($createdVolumeInspectExit -ne 0 -or $createdVolumes.Count -ne 1) { throw 'Expected one disposable volume in the isolated Compose project.' }

        $afterFingerprint = (& python $fixtureHelper --fingerprint $sourceRoot 2>&1 | Out-String).Trim()
        if ($LASTEXITCODE -ne 0) { throw 'Generated source fingerprinting failed after Docker run.' }
        $hostSourceUnchanged = $beforeFingerprint -ceq $afterFingerprint
        if (-not $hostSourceUnchanged) { throw 'Protected generated source changed during Docker run.' }
    } finally {
        Pop-Location
    }
} catch {
    $failure = $_.Exception.Message
} finally {
    try {
        Push-Location $testRoot
        $downOutput = @(& docker compose --project-name $project --file compose.yaml down --remove-orphans --rmi local --volumes 2>&1)
        $downExit = $LASTEXITCODE
        Pop-Location
    } catch {
        if (-not $failure) { $failure = "Scoped Docker Compose cleanup failed: $($_.Exception.Message)" }
        if ((Get-Location).Path -eq $testRoot) { Pop-Location }
    }
    try {
        $remainingContainers = @(& docker ps --quiet --all --filter "label=com.docker.compose.project=$project" 2>&1 | Where-Object { [string]$_ -match '\S' })
        $containerInspectExit = $LASTEXITCODE
        $remainingNetworks = @(& docker network ls --quiet --filter "label=com.docker.compose.project=$project" 2>&1 | Where-Object { [string]$_ -match '\S' })
        $networkInspectExit = $LASTEXITCODE
        $remainingVolumes = @(& docker volume ls --quiet --filter "label=com.docker.compose.project=$project" 2>&1 | Where-Object { [string]$_ -match '\S' })
        $volumeInspectExit = $LASTEXITCODE
        $cleanupVerified = $downExit -eq 0 -and $containerInspectExit -eq 0 -and $networkInspectExit -eq 0 -and $volumeInspectExit -eq 0 -and $remainingContainers.Count -eq 0 -and $remainingNetworks.Count -eq 0 -and $remainingVolumes.Count -eq 0
        if (-not $cleanupVerified -and -not $failure) {
            $failure = 'Scoped Docker cleanup did not verify that project containers, networks, and volumes stopped and were removed.'
        }
    } catch {
        if (-not $failure) { $failure = "Scoped Docker cleanup inspection failed: $($_.Exception.Message)" }
    }

    $userHome = if ($env:USERPROFILE) { [System.IO.Path]::GetFullPath($env:USERPROFILE) } else { '' }
    $dockerVersionOutput = @(& docker version --format '{{.Client.Version}} / {{.Server.Version}}' 2>&1)
    $dockerVersionExit = $LASTEXITCODE
    $composeVersionOutput = @(& docker compose version 2>&1)
    $composeVersionExit = $LASTEXITCODE
    if ($failure) {
        $failure = ConvertTo-SafeText @($failure) $runRoot $repoRoot $userHome
    }

    if (-not $failure -and $cleanupVerified -and (Test-Path -LiteralPath $runRoot)) {
        $resolvedTarget = (Resolve-Path -LiteralPath $runRoot).Path
        if (-not $resolvedTarget.StartsWith($runsRoot + $separator, [System.StringComparison]::OrdinalIgnoreCase)) {
            $failure = 'Refusing to remove a path outside the dedicated issue #6 tests directory.'
        } else {
            Remove-Item -LiteralPath $resolvedTarget -Recurse -Force
            $runDirectoryRemoved = -not (Test-Path -LiteralPath $resolvedTarget)
        }
    }

    foreach ($name in $oldEnvironment.Keys) {
        if ($null -ne $oldEnvironment[$name]) { Set-Item -LiteralPath "Env:$name" -Value $oldEnvironment[$name].Value }
        else { Remove-Item -LiteralPath "Env:$name" -ErrorAction SilentlyContinue }
    }

    $evidence = [ordered]@{
        provenance = 'generated synthetic fixtures only; no owner data, credentials, user data mounts, Docker socket, or production services'
        base_commit = $baseCommit
        tested_head = $testedHead
        base_is_ancestor = ($baseAncestorExit -eq 0)
        docker = [ordered]@{
            client_server_version = ConvertTo-SafeText $dockerVersionOutput $runRoot $repoRoot $userHome
            client_server_exit_code = $dockerVersionExit
            compose_version = ConvertTo-SafeText $composeVersionOutput $runRoot $repoRoot $userHome
            compose_exit_code = $composeVersionExit
        }
        compose_project = $project
        image_tag = $image
        commands = $commands
        exit_codes = [ordered]@{
            fixture_create = $fixtureCreateExit
            build = $buildExit
            integration = $runExit
            down = $downExit
            inspect_containers = $containerInspectExit
            inspect_networks = $networkInspectExit
            inspect_volumes = $volumeInspectExit
            inspect_created_volumes = $createdVolumeInspectExit
            script = if ($failure) { 1 } else { 0 }
        }
        output = [ordered]@{
            fixture_create = ConvertTo-SafeText $fixtureCreateOutput $runRoot $repoRoot $userHome
            build = ConvertTo-SafeText $buildOutput $runRoot $repoRoot $userHome
            integration = ConvertTo-SafeText $runOutput $runRoot $repoRoot $userHome
            cleanup = ConvertTo-SafeText $downOutput $runRoot $repoRoot $userHome
        }
        assertions = $containerSummary
        cleanup = [ordered]@{
            down_exit_code = $downExit
            disposable_volumes_before_removal = $createdVolumes.Count
            remaining_project_containers = $remainingContainers.Count
            remaining_project_networks = $remainingNetworks.Count
            remaining_project_volumes = $remainingVolumes.Count
            verified = $cleanupVerified
            generated_source_unchanged = $hostSourceUnchanged
            generated_run_directory_removed = $runDirectoryRemoved
        }
        outcome = if ($failure) { 'failed' } else { 'passed' }
        failure = $failure
    }
    [System.IO.File]::WriteAllText($evidencePath, ($evidence | ConvertTo-Json -Depth 10) + "`n", [System.Text.UTF8Encoding]::new($false))
}

if ($failure) {
    Write-Error $failure
    exit 1
}
Write-Output ("Docker issue #6 E2E passed; sanitized evidence: {0}" -f $evidencePath)
