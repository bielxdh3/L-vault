$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$runId = [guid]::NewGuid().ToString('N')
$project = "lvault-issue8-$runId"
$runRoot = Join-Path $PSScriptRoot ".runtime/runs/$runId"
New-Item -ItemType Directory -Force -Path $runRoot | Out-Null

& (Join-Path $PSScriptRoot 'fetch-model.ps1')

$compose = @('compose', '--project-directory', $repoRoot, '--project-name', $project,
    '-f', (Join-Path $PSScriptRoot 'compose.yaml'))
$dockerVersion = (& docker version --format '{{.Client.Version}}/{{.Server.Version}}') -join ''
$composeVersion = (& docker compose version --short) -join ''
$buildExitCode = $null
$runExitCode = $null
$cleanupExitCode = -1
$containerCheckExitCode = -1
$volumeCheckExitCode = -1
$remainingContainers = @()
$remainingVolumes = @()
$failure = $null
Push-Location $repoRoot
try {
    $buildOutput = & docker @compose --progress plain build 2>&1
    $buildExitCode = $LASTEXITCODE
    $buildOutput | Set-Content -LiteralPath (Join-Path $runRoot 'docker-build.log') -Encoding utf8
    $buildOutput | Write-Output
    if ($buildExitCode -ne 0) {
        throw "Docker image build failed with exit code $buildExitCode."
    }

    $dockerOutput = & docker @compose run --rm semantic-e2e 2>&1
    $runExitCode = $LASTEXITCODE
    $dockerOutput | Set-Content -LiteralPath (Join-Path $runRoot 'docker-output.log') -Encoding utf8
    $dockerOutput | Write-Output
    if ($runExitCode -ne 0) {
        throw "Docker E2E run failed with exit code $runExitCode."
    }
} catch {
    $failure = $_.Exception.Message
} finally {
    try {
        $cleanupOutput = & docker @compose down --remove-orphans --volumes 2>&1
        $cleanupExitCode = $LASTEXITCODE
    } catch {
        $cleanupOutput = @($_.Exception.Message)
        $cleanupExitCode = -1
    }
    $cleanupText = @($cleanupOutput) -join [Environment]::NewLine
    Set-Content -LiteralPath (Join-Path $runRoot 'docker-teardown.log') -Value $cleanupText -Encoding utf8
    $cleanupOutput | Write-Output

    try {
        $remainingContainers = @(& docker ps -a -q --filter "label=com.docker.compose.project=$project")
        $containerCheckExitCode = $LASTEXITCODE
        $remainingVolumes = @(& docker volume ls -q --filter "label=com.docker.compose.project=$project")
        $volumeCheckExitCode = $LASTEXITCODE
    } catch {
        $failure = @($failure, "Scoped teardown verification failed: $($_.Exception.Message)" | Where-Object { $_ }) -join ' '
    }

    $summary = [ordered]@{
        command = '& .\tests\issue8\run-e2e.ps1'
        head_sha = (& git -C $repoRoot rev-parse HEAD).Trim()
        docker_client_server = $dockerVersion
        compose_version = $composeVersion
        compose_project = $project
        build_exit_code = $buildExitCode
        run_exit_code = $runExitCode
        failure = $failure
        cleanup_exit_code = $cleanupExitCode
        container_check_exit_code = $containerCheckExitCode
        remaining_containers = @($remainingContainers | Where-Object { $_ })
        volume_check_exit_code = $volumeCheckExitCode
        remaining_volumes = @($remainingVolumes | Where-Object { $_ })
    }
    $summary | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $runRoot 'run-summary.json') -Encoding utf8
    Pop-Location
}

if ($cleanupExitCode -ne 0 -or $containerCheckExitCode -ne 0 -or $volumeCheckExitCode -ne 0 -or
    $remainingContainers.Count -ne 0 -or $remainingVolumes.Count -ne 0) {
    throw "Scoped teardown could not be verified for Compose project $project."
}
if ($failure) {
    throw $failure
}
Write-Output "Teardown verified: project=$project containers=0 volumes=0."
Write-Output "Docker evidence retained in tests/issue8/.runtime/runs/$runId."
