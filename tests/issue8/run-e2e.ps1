$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false

function Invoke-DockerCommand {
    param([string[]]$Arguments)
    $savedErrorActionPreference = $ErrorActionPreference
    try {
        $ErrorActionPreference = 'Continue'
        $output = & docker @Arguments 2>&1
        $exitCode = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $savedErrorActionPreference
    }
    [pscustomobject]@{ Output = @($output); ExitCode = $exitCode }
}

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$runId = [guid]::NewGuid().ToString('N')
$project = "lvault-issue8-$runId"
$runRoot = Join-Path $PSScriptRoot ".runtime/runs/$runId"
New-Item -ItemType Directory -Force -Path $runRoot | Out-Null

& (Join-Path $PSScriptRoot 'fetch-model.ps1')

$compose = @('compose', '--project-directory', $repoRoot, '--project-name', $project,
    '-f', (Join-Path $PSScriptRoot 'compose.yaml'))
$dockerVersionResult = Invoke-DockerCommand -Arguments @('version', '--format', '{{.Client.Version}}/{{.Server.Version}}')
$composeVersionResult = Invoke-DockerCommand -Arguments @('compose', 'version', '--short')
$dockerVersion = (@($dockerVersionResult.Output) -join '').Trim()
$composeVersion = (@($composeVersionResult.Output) -join '').Trim()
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
    $buildResult = Invoke-DockerCommand -Arguments ($compose + @('--progress', 'plain', 'build'))
    $buildOutput = @($buildResult.Output)
    $buildExitCode = $buildResult.ExitCode
    $buildOutput | Set-Content -LiteralPath (Join-Path $runRoot 'docker-build.log') -Encoding utf8
    $buildOutput | Write-Output
    if ($buildExitCode -ne 0) {
        throw "Docker image build failed with exit code $buildExitCode."
    }

    $runResult = Invoke-DockerCommand -Arguments ($compose + @('run', '--rm', 'semantic-e2e'))
    $dockerOutput = @($runResult.Output)
    $runExitCode = $runResult.ExitCode
    $dockerOutput | Set-Content -LiteralPath (Join-Path $runRoot 'docker-output.log') -Encoding utf8
    $dockerOutput | Write-Output
    if ($runExitCode -ne 0) {
        throw "Docker E2E run failed with exit code $runExitCode."
    }
} catch {
    $failure = $_.Exception.Message
} finally {
    try {
        $cleanupResult = Invoke-DockerCommand -Arguments ($compose + @('down', '--remove-orphans', '--volumes'))
        $cleanupOutput = @($cleanupResult.Output)
        $cleanupExitCode = $cleanupResult.ExitCode
    } catch {
        $cleanupOutput = @($_.Exception.Message)
        $cleanupExitCode = -1
    }
    $cleanupText = @($cleanupOutput) -join [Environment]::NewLine
    Set-Content -LiteralPath (Join-Path $runRoot 'docker-teardown.log') -Value $cleanupText -Encoding utf8
    $cleanupOutput | Write-Output

    try {
        $containerResult = Invoke-DockerCommand -Arguments @('ps', '-a', '-q', '--filter', "label=com.docker.compose.project=$project")
        $remainingContainers = @($containerResult.Output | Where-Object { $_ })
        $containerCheckExitCode = $containerResult.ExitCode
        $volumeResult = Invoke-DockerCommand -Arguments @('volume', 'ls', '-q', '--filter', "label=com.docker.compose.project=$project")
        $remainingVolumes = @($volumeResult.Output | Where-Object { $_ })
        $volumeCheckExitCode = $volumeResult.ExitCode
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
