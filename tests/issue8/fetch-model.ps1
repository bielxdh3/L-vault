$ErrorActionPreference = 'Stop'

$manifestPath = Join-Path $PSScriptRoot 'model-manifest.json'
$manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
$runtimeRoot = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot '.runtime'))
if ([System.IO.Path]::GetPathRoot($runtimeRoot) -ne 'E:\') {
    throw 'Issue 8 public model cache must remain on E:.'
}
$modelRoot = Join-Path $runtimeRoot 'model'
New-Item -ItemType Directory -Force -Path $modelRoot | Out-Null
$baseUri = "https://huggingface.co/$($manifest.repository)/resolve/$($manifest.revision)/"

foreach ($item in $manifest.files) {
    if ($item.local_name -notmatch '^[A-Za-z0-9._-]+$' -or $item.sha256 -notmatch '^[0-9a-f]{64}$') {
        throw 'The checked-in model manifest contains an unsafe name or invalid digest.'
    }
    $target = Join-Path $modelRoot $item.local_name
    $matchesDigest = $false
    if (Test-Path -LiteralPath $target -PathType Leaf) {
        $matchesDigest = (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash.ToLowerInvariant() -eq $item.sha256
    }
    if (-not $matchesDigest) {
        if (Test-Path -LiteralPath $target) {
            Remove-Item -LiteralPath $target -Force
        }
        $partial = "$target.download"
        try {
            Invoke-WebRequest -Uri ($baseUri + $item.path) -OutFile $partial -MaximumRedirection 8
            $actual = (Get-FileHash -LiteralPath $partial -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($actual -ne $item.sha256) {
                throw "SHA-256 mismatch for $($item.local_name)."
            }
            Move-Item -LiteralPath $partial -Destination $target
        } finally {
            if (Test-Path -LiteralPath $partial) {
                Remove-Item -LiteralPath $partial -Force
            }
        }
    }
    $actual = (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $item.sha256) {
        throw "SHA-256 mismatch for $($item.local_name)."
    }
    Write-Output "$($item.local_name) sha256=$actual"
}
Write-Output "Model $($manifest.repository) revision $($manifest.revision); license $($manifest.license)."
