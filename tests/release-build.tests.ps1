# Standalone tests for post-link verification. No Cargo build, network or Pester needed.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
. (Join-Path $root 'scripts\release.ps1')
$dir = Join-Path $root ('target\release-script-test-' + [guid]::NewGuid().ToString('N'))
[void][IO.Directory]::CreateDirectory($dir)
$exe = Join-Path $dir 'ftx.exe'
$readme = Join-Path $dir 'README.md'
$manifest = Join-Path $dir 'release-manifest.json'
function Assert($condition, $reason) { if (!$condition) { throw $reason } }
try {
    $paths = @('Q:\Demo User', 'Q:\myproject')
    foreach ($sample in @('Q:/Demo User/source', 'q:\MyProject\src\file.rs', 'Q:/Demo User\mixed')) {
        foreach ($encoding in @([Text.Encoding]::UTF8, [Text.Encoding]::Unicode)) {
            foreach ($offset in @(0, 1)) {
                [byte[]] $bytes = @(0) * $offset + $encoding.GetBytes($sample)
                [IO.File]::WriteAllBytes($exe, $bytes)
                $blocked = $false
                try { Assert-ReleasePathsAbsent $exe $paths } catch { $blocked = $true }
                Assert $blocked "Missed $sample / $($encoding.WebName) / offset $offset"
            }
        }
    }
    [IO.File]::WriteAllText($exe, '/ftx/src/lib.rs')
    Assert-ReleasePathsAbsent $exe $paths
    $original = "head<LF><!-- release:begin --><LF>old<LF><!-- release:end --><LF>tail".Replace('<LF>', [Environment]::NewLine)
    [IO.File]::WriteAllText($readme, $original)
    $info = [ordered]@{ profile='release'; target='test-target'; rustc='test-rustc' }
    Write-ReleaseRecord $exe '2.3.4' $info $readme
    $actual = Get-Content -Raw -LiteralPath $manifest | ConvertFrom-Json
    $sum = (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash
    Assert ($actual.sha256 -ceq $sum -and $actual.version -ceq '2.3.4') 'Wrong artifact identity'
    Assert ($actual.size_bytes -eq (Get-Item $exe).Length -and $actual.build.target -ceq 'test-target') 'Wrong size or build record'
    $once = [IO.File]::ReadAllText($readme)
    Assert ($once.Contains($sum) -and $once.StartsWith('head') -and $once.EndsWith('tail') -and !$once.Contains('old')) 'README block/content not preserved'
    Write-ReleaseRecord $exe '2.3.4' $info $readme
    Assert ($once -ceq [IO.File]::ReadAllText($readme)) 'Not idempotent'
    [IO.File]::AppendAllText($exe, 'changed')
    Write-ReleaseRecord $exe '2.3.5' $info $readme
    $new = Get-Content -Raw -LiteralPath $manifest | ConvertFrom-Json
    Assert ($new.sha256 -cne $sum -and $new.version -ceq '2.3.5' -and !([IO.File]::ReadAllText($readme).Contains($sum))) 'Stale manifest or README'
    [IO.File]::WriteAllText($readme, 'no markers')
    $rejected = $false
    try { Write-ReleaseRecord $exe '2.3.5' $info $readme } catch { $rejected = $true }
    Assert $rejected 'Missing release marker should fail the build'
    Write-Output 'PASS: path scan (UTF-8/UTF-16/odd offset), release digest/version/parameters, README boundaries, idempotency, stale-hash update and bad README rejection.'
} finally {
    foreach ($f in @($exe,$readme,$manifest)) { if ([IO.File]::Exists($f)) { [IO.File]::Delete($f) } }
    [IO.Directory]::Delete($dir)
}
