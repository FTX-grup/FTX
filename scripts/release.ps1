# Post-link release helpers; plain Windows PowerShell 5.1+/PowerShell 7.
function Get-ReleasePathMap([string] $project, [string] $target, [string] $sysroot) {
    $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
    $mappings = [ordered]@{}
    foreach ($pair in @(
        @($env:USERPROFILE, '/build/home'), @($project, '/build/ftx'),
        @($cargoHome, '/build/cargo'), @($sysroot, '/build/rust'),
        @($target, '/build/target')
    )) {
        if (!$pair[0]) { continue }
        $path = [IO.Path]::GetFullPath($pair[0]).TrimEnd('\', '/')
        if ($path -eq [IO.Path]::GetPathRoot($path).TrimEnd('\','/')) {
            throw 'Release builds need a dedicated source, Cargo, toolchain and target directory.'
        }
        $mappings[$path] = $pair[1]
    }
    return $mappings
}

function Get-ReleaseRustFlags($maps) {
    # Rust gives the last matching prefix priority; nested mappings must come last.
    foreach ($key in @($maps.Keys | Sort-Object { $_.Length })) {
        "--remap-path-prefix=$key=$($maps[$key])"
        $forward = $key.Replace('\','/')
        if ($forward -cne $key) { "--remap-path-prefix=$forward=$($maps[$key])" }
    }
    '-Clink-arg=/Brepro'
    '-Clink-arg=/PDBALTPATH:%_PDB%'
}

function Assert-ReleasePathsAbsent([string] $exe, [string[]] $privatePaths) {
    # Decode independently at both possible UTF-16LE alignments. UTF-8 also covers ASCII.
    # Never modify the PE, or print matched bytes (they can contain private user data).
    $bytes = [IO.File]::ReadAllBytes($exe)
    if (!$bytes.Length) { throw 'No release binary to verify.' }
    $needles = @($privatePaths | Where-Object { $_ } | ForEach-Object { $_.Replace('\','/') } | Select-Object -Unique)
    foreach ($i in @(0,1,2)) {
        if ($i -eq 0) { $s = [Text.Encoding]::UTF8.GetString($bytes) }
        else {
            $offset = $i - 1
            $len = $bytes.Length - $offset
            $s = [Text.Encoding]::Unicode.GetString($bytes, $offset, $len - ($len % 2))
        }
        $s = $s.Replace('\','/')
        foreach ($n in $needles) {
            if ($s.IndexOf($n,[StringComparison]::OrdinalIgnoreCase) -ge 0) {
                throw 'Release rejected: a private source, user, target or toolchain path remains in the EXE.'
            }
        }
    }
}

function Set-ReleaseText([string] $path, [string] $value) {
    if ([IO.File]::Exists($path) -and ([IO.File]::ReadAllText($path) -ceq $value)) { return }
    $temp = $path + '.' + [guid]::NewGuid().ToString('N') + '.tmp'
    try {
        [IO.File]::WriteAllText($temp, $value, [Text.UTF8Encoding]::new($false))
        if ([IO.File]::Exists($path)) {
            # Call the .NET method without PowerShell coercing a null backup file to "".
            $replace = [IO.File].GetMethod('Replace',[type[]]@([string],[string],[string]))
            $null = $replace.Invoke($null,[object[]]@($temp,$path,$null))
        } else { [IO.File]::Move($temp,$path) }
    } finally { if ([IO.File]::Exists($temp)) { [IO.File]::Delete($temp) } }
}

function Write-ReleaseRecord([string] $exe, [string] $version, $build, [string] $readme) {
    $binary = Get-Item -LiteralPath $exe -ErrorAction Stop
    $sum = (Get-FileHash -LiteralPath $binary.FullName -Algorithm SHA256).Hash
    $record = [ordered]@{
        schema_version = 1; product = 'FTX'; version = $version; file = $binary.Name
        size_bytes = $binary.Length; sha256 = $sum; build = $build
    }
    $text = [IO.File]::ReadAllText($readme)
    $begin = '<!-- release:begin -->'; $end = '<!-- release:end -->'
    $start = $text.IndexOf($begin,[StringComparison]::Ordinal)
    $finish = $text.IndexOf($end,[StringComparison]::Ordinal)
    if ($start -lt 0 -or $finish -le $start -or
        $start -ne $text.LastIndexOf($begin,[StringComparison]::Ordinal) -or
        $finish -ne $text.LastIndexOf($end,[StringComparison]::Ordinal)) {
        throw 'README release markers are missing, duplicated, or out of order.'
    }
    $nl = if ($text.Contains([Environment]::NewLine)) { [Environment]::NewLine } else { [char]10 }
    $items = @(
        $begin,
        ('- Product version: ' + $version),
        ('- Windows executable: ' + $binary.Name + ' (' + $binary.Length + ' bytes, ' + $build.target + ')'),
        ('- SHA-256: ' + $sum),
        $end
    )
    $nextReadme = $text.Substring(0,$start) + ($items -join $nl) + $text.Substring($finish + $end.Length)
    $manifest = Join-Path $binary.DirectoryName 'release-manifest.json'
    Set-ReleaseText $manifest (($record | ConvertTo-Json -Depth 6) + [Environment]::NewLine)
    Set-ReleaseText $readme $nextReadme
}
