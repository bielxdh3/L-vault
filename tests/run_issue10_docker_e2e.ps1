param(
    [string]$DataRoot
)

$ErrorActionPreference = 'Stop'
$isWindowsHost = $env:OS -eq 'Windows_NT'
if ([string]::IsNullOrWhiteSpace($DataRoot)) {
    if ($isWindowsHost) {
        $DataRoot = 'E:\L-vault-issue10-docker-e2e'
    } else {
        $DataRoot = Join-Path ([System.IO.Path]::GetTempPath()) 'L-vault-issue10-docker-e2e'
    }
}
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$repoDrive = [System.IO.Path]::GetPathRoot($repoRoot)
$dataRootPath = [System.IO.Path]::GetFullPath($DataRoot)
if ($isWindowsHost -and ($repoDrive -ne 'E:\' -or [System.IO.Path]::GetPathRoot($dataRootPath) -ne 'E:\')) {
    throw 'The repository and Issue #10 output root must both be on E:.'
}

$headSha = (& git -C $repoRoot rev-parse HEAD).Trim()
if ($LASTEXITCODE -ne 0 -or $headSha -notmatch '^[0-9a-fA-F]{40}$') {
    throw 'Could not determine the tested Git head.'
}
$runCommand = '.\tests\run_issue10_docker_e2e.ps1'
$runName = 'run-' + [guid]::NewGuid().ToString('N')
$jobRoot = Join-Path $dataRootPath $runName
$evidenceRoot = Join-Path $jobRoot 'evidence'
$controlRoot = Join-Path $jobRoot 'control'
$custodyRoot = Join-Path $jobRoot 'custody'
$composeLogRoot = Join-Path $jobRoot 'host-logs'
$buildRoot = Join-Path $jobRoot 'build-context'
$composeFile = Join-Path $PSScriptRoot 'issue10_docker_e2e.compose.yaml'
$projectName = 'lvault-issue10-' + [guid]::NewGuid().ToString('N').Substring(0, 12)
$imageName = $projectName + ':e2e'

if (Test-Path -LiteralPath $jobRoot) {
    throw 'The generated run directory already exists; refusing to reuse it.'
}
New-Item -ItemType Directory -Path $evidenceRoot, $controlRoot, $custodyRoot, $buildRoot, $composeLogRoot | Out-Null
Copy-Item -LiteralPath (Join-Path $repoRoot 'pyproject.toml') -Destination $buildRoot
Copy-Item -LiteralPath (Join-Path $repoRoot 'src') -Destination $buildRoot -Recurse
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'issue10_docker_e2e.Dockerfile') -Destination (Join-Path $buildRoot 'Dockerfile')
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'issue10_docker_e2e.py') -Destination (Join-Path $buildRoot 'issue10_docker_e2e.py')
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'issue10_docker_e2e_sitecustomize.py') -Destination (Join-Path $buildRoot 'issue10_docker_e2e_sitecustomize.py')

$env:ISSUE10_JOB_DIR = $jobRoot.Replace('\', '/')
$env:ISSUE10_IMAGE_NAME = $imageName
$env:ISSUE10_HEAD_SHA = $headSha.ToLowerInvariant()
$env:ISSUE10_RUN_COMMAND = $runCommand
$env:ISSUE10_PROJECT_NAME = $projectName
$captureExit = 1
$verifyExit = 1
$cleanupExit = 1
$containerCheckExit = 1
$volumeCheckExit = 1
$remainingContainers = @()
$remainingVolumes = @()
$captureOutput = @()
$verifyOutput = @()
$runFailure = $null
$runnerOwner = $null
$bindMountOwnershipExit = 0
$runnerOwnershipRestoreExit = 0

function Invoke-StreamingDockerCommand {
    param(
        [string[]]$Arguments,
        [string]$LogPath
    )
    $savedErrorActionPreference = $ErrorActionPreference
    try {
        $ErrorActionPreference = 'Continue'
        [System.IO.File]::WriteAllText($LogPath, '')
        $output = @(& docker @Arguments 2>&1 | ForEach-Object {
            $line = $_.ToString()
            Write-Host $line
            [System.IO.File]::AppendAllText($LogPath, $line + [Environment]::NewLine)
            $line
        })
        $exitCode = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $savedErrorActionPreference
    }
    [pscustomobject]@{ Output = @($output); ExitCode = $exitCode }
}

function Get-PhaseSummary($lines, $phaseName) {
    foreach ($candidate in $lines) {
        $line = "$candidate".Trim()
        if (-not $line.StartsWith('{')) { continue }
        try { $payload = $line | ConvertFrom-Json } catch { continue }
        if ($payload.phase -eq $phaseName -or $payload.status -eq 'failed') { return $payload }
    }
    return $null
}

$previousErrorActionPreference = $ErrorActionPreference
try {
    $ErrorActionPreference = 'Continue'
    if (-not $isWindowsHost) {
        $runnerUid = (& id -u).Trim()
        $runnerUidExit = $LASTEXITCODE
        $runnerGid = (& id -g).Trim()
        $runnerGidExit = $LASTEXITCODE
        if ($runnerUidExit -ne 0 -or $runnerGidExit -ne 0 -or $runnerUid -notmatch '^\d+$' -or $runnerGid -notmatch '^\d+$') {
            $runFailure = 'runner_identity_unavailable'
            $bindMountOwnershipExit = 1
        } else {
            $runnerOwner = '{0}:{1}' -f $runnerUid, $runnerGid
            & sudo chown -R '10001:10001' -- $evidenceRoot $controlRoot $custodyRoot
            $bindMountOwnershipExit = $LASTEXITCODE
            if ($bindMountOwnershipExit -ne 0) { $runFailure = 'bind_mount_ownership_failed' }
        }
    }
    if ($null -eq $runFailure) {
        $captureLogPath = Join-Path $composeLogRoot 'compose-capture.log'
        Write-Host '[issue10-docker] phase=capture status=started'
        $captureResult = Invoke-StreamingDockerCommand -Arguments @(
            'compose', '--progress', 'plain', '--project-name', $projectName, '--file', $composeFile,
            'run', '--build', '--rm', 'capture'
        ) -LogPath $captureLogPath
        $captureOutput = @($captureResult.Output)
        $captureExit = $captureResult.ExitCode
        Write-Host ("[issue10-docker] phase=capture status=completed exit_code={0}" -f $captureExit)
        if ($captureExit -ne 0) {
            $runFailure = 'capture_failed'
        } else {
            $verifyLogPath = Join-Path $composeLogRoot 'compose-verify.log'
            Write-Host '[issue10-docker] phase=verify status=started'
            $verifyResult = Invoke-StreamingDockerCommand -Arguments @(
                'compose', '--progress', 'plain', '--project-name', $projectName, '--file', $composeFile,
                'run', '--rm', 'verify'
            ) -LogPath $verifyLogPath
            $verifyOutput = @($verifyResult.Output)
            $verifyExit = $verifyResult.ExitCode
            Write-Host ("[issue10-docker] phase=verify status=completed exit_code={0}" -f $verifyExit)
            if ($verifyExit -ne 0) { $runFailure = 'verification_failed' }
        }
    }
} catch {
    $runFailure = 'compose_invocation_failed'
} finally {
    $ErrorActionPreference = 'Continue'
    try {
        & docker compose --project-name $projectName --file $composeFile down --remove-orphans --volumes 1>$null 2>$null
        $cleanupExit = $LASTEXITCODE
    } catch {
        $cleanupExit = 1
    }
    try {
        $remainingContainers = @(& docker container ls --all --quiet --filter "label=com.docker.compose.project=$projectName" 2>$null | Where-Object { $_ })
        $containerCheckExit = $LASTEXITCODE
    } catch {
        $containerCheckExit = 1
    }
    try {
        $remainingVolumes = @(& docker volume ls --quiet --filter "label=com.docker.compose.project=$projectName" 2>$null | Where-Object { $_ })
        $volumeCheckExit = $LASTEXITCODE
    } catch {
        $volumeCheckExit = 1
    }
    if ($null -ne $runnerOwner) {
        try {
            & sudo chown -R $runnerOwner -- $evidenceRoot $controlRoot $custodyRoot
            $runnerOwnershipRestoreExit = $LASTEXITCODE
        } catch {
            $runnerOwnershipRestoreExit = 1
        }
        if ($runnerOwnershipRestoreExit -ne 0 -and $null -eq $runFailure) { $runFailure = 'runner_ownership_restore_failed' }
    }
    $ErrorActionPreference = $previousErrorActionPreference
    Remove-Item Env:\ISSUE10_JOB_DIR, Env:\ISSUE10_IMAGE_NAME, Env:\ISSUE10_HEAD_SHA, Env:\ISSUE10_RUN_COMMAND, Env:\ISSUE10_PROJECT_NAME -ErrorAction SilentlyContinue
}

$teardownVerified = $cleanupExit -eq 0 -and $containerCheckExit -eq 0 -and $volumeCheckExit -eq 0 -and $remainingContainers.Count -eq 0 -and $remainingVolumes.Count -eq 0
$runPassed = $null -eq $runFailure -and $captureExit -eq 0 -and $verifyExit -eq 0 -and $bindMountOwnershipExit -eq 0 -and $runnerOwnershipRestoreExit -eq 0
$overallPassed = $runPassed -and $teardownVerified
$runExit = if ($overallPassed) { 0 } else { 1 }
$summary = [ordered]@{
    schema = 1
    command = $runCommand
    head_sha = $headSha.ToLowerInvariant()
    compose_project = $projectName
    image = $imageName
    capture_exit_code = $captureExit
    capture_output = Get-PhaseSummary $captureOutput 'capture'
    verify_exit_code = $verifyExit
    verify_output = Get-PhaseSummary $verifyOutput 'verify'
    bind_mount_ownership_exit_code = $bindMountOwnershipExit
    runner_ownership_restore_exit_code = $runnerOwnershipRestoreExit
    run_failure = $runFailure
    e2e_status = if ($runPassed) { 'passed' } else { 'incomplete' }
    run_status = if ($overallPassed) { 'passed' } else { 'incomplete' }
    run_exit_code = $runExit
    teardown = [ordered]@{
        command_exit_code = $cleanupExit
        container_query_exit_code = $containerCheckExit
        volume_query_exit_code = $volumeCheckExit
        remaining_project_containers = $remainingContainers.Count
        remaining_project_volumes = $remainingVolumes.Count
        verified = $teardownVerified
    }
}
$summaryPath = Join-Path $evidenceRoot 'execution.json'
[System.IO.File]::WriteAllText($summaryPath, ($summary | ConvertTo-Json -Depth 10 -Compress) + "`n", [System.Text.UTF8Encoding]::new($false))

$e2eEvidencePath = Join-Path $evidenceRoot 'issue10-docker-e2e.json'
if ((Test-Path -LiteralPath $e2eEvidencePath) -and $runPassed -and $teardownVerified) {
    $e2eEvidence = Get-Content -LiteralPath $e2eEvidencePath -Raw | ConvertFrom-Json
    $e2eEvidence.execution | Add-Member -NotePropertyName run_status -NotePropertyValue 'passed' -Force
    $e2eEvidence.execution | Add-Member -NotePropertyName command_exit_code -NotePropertyValue 0 -Force
    $e2eEvidence.execution | Add-Member -NotePropertyName teardown_verified -NotePropertyValue $true -Force
    $e2eEvidence | ConvertTo-Json -Depth 30 -Compress | Set-Content -LiteralPath $e2eEvidencePath -Encoding utf8
}

Write-Output ($summary | ConvertTo-Json -Depth 10 -Compress)
if ($runExit -ne 0) { exit $runExit }
