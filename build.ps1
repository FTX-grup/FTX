[CmdletBinding()]
param(
    [ValidateSet('check', 'test', 'release-test', 'debug', 'release')]
    [string] $Mode = 'release',
    [ValidateRange(0, 128)]
    [int] $Jobs = 0,
    [switch] $Online
)

$ErrorActionPreference = 'Stop'
$project = $PSScriptRoot
$previous = @{}

function Set-BuildEnvironment([string] $Name, [string] $Value) {
    if (!$previous.ContainsKey($Name)) {
        $previous[$Name] = [Environment]::GetEnvironmentVariable($Name, 'Process')
    }
    [Environment]::SetEnvironmentVariable($Name, $Value, 'Process')
}

Push-Location -LiteralPath $project
try {
    if (!(Get-Command link.exe -ErrorAction SilentlyContinue) -or !$env:VCToolsInstallDir) {
        $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
        if (!(Test-Path -LiteralPath $vswhere)) {
            throw 'Install Visual Studio 2022 or Build Tools with the Desktop development with C++ workload.'
        }
        $install = (& $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath |
            Select-Object -First 1)
        if (!$install) {
            throw 'No Visual Studio installation with the x64/x86 C++ toolset was found.'
        }
        $vcvars = Join-Path $install 'VC\Auxiliary\Build\vcvars64.bat'
        if (!(Test-Path -LiteralPath $vcvars -PathType Leaf)) {
            throw "Visual Studio x64 developer environment missing: $vcvars"
        }

        # Capture only build-related variables, never print the full environment.
        $environment = & $env:ComSpec /d /c ('call "{0}" >nul && set' -f $vcvars)
        if ($LASTEXITCODE -ne 0) {
            throw 'Visual Studio developer environment setup failed.'
        }
        $allowed = @(
            'PATH', 'INCLUDE', 'LIB', 'LIBPATH', 'WindowsSdkDir',
            'WindowsSDKVersion', 'UniversalCRTSdkDir', 'UCRTVersion', 'WindowsSdkBinPath',
            'WindowsSdkVerBinPath', 'VCToolsInstallDir', 'VCToolsVersion', 'VCINSTALLDIR',
            'VSINSTALLDIR', 'VisualStudioVersion', 'Platform', 'VSCMD_ARG_TGT_ARCH',
            'VSCMD_ARG_HOST_ARCH', 'VSCMD_VER', 'FrameworkDir', 'FrameworkVersion'
        )
        foreach ($line in $environment) {
            $pair = [string]$line -split '=', 2
            if ($pair.Count -eq 2 -and $allowed -contains $pair[0]) {
                Set-BuildEnvironment $pair[0] $pair[1]
            }
        }
    }

    # A trusted project-local, extracted Windows SDK can be used when the
    # installed Visual Studio toolset is missing Windows SDK headers/libs.
    $sdk = Join-Path $project '.toolchain\sdk'
    $sdkLib = Join-Path $sdk 'Lib'
    if (Test-Path -LiteralPath $sdkLib -PathType Container) {
        $sdkVersion = Get-ChildItem -LiteralPath $sdkLib -Directory |
            Where-Object {
                $_.Name -match '^\d+\.\d+\.\d+\.\d+$' -and
                (Test-Path -LiteralPath (Join-Path $_.FullName 'um\x64\kernel32.lib')) -and
                (Test-Path -LiteralPath (Join-Path $_.FullName 'ucrt\x64\ucrt.lib')) -and
                (Test-Path -LiteralPath (Join-Path $sdk ('Include\{0}\um\Windows.h' -f $_.Name))) -and
                (Test-Path -LiteralPath (Join-Path $sdk ('Include\{0}\shared\winapifamily.h' -f $_.Name)))
            } | Sort-Object { [version]$_.Name } -Descending | Select-Object -First 1
        if ($sdkVersion) {
            $lib = @(
                (Join-Path $sdkVersion.FullName 'um\x64'),
                (Join-Path $sdkVersion.FullName 'ucrt\x64')
            )
            $headerBase = Join-Path $sdk ('Include\{0}' -f $sdkVersion.Name)
            $include = @('ucrt', 'shared', 'um', 'winrt', 'cppwinrt') |
                ForEach-Object { Join-Path $headerBase $_ } |
                Where-Object { Test-Path -LiteralPath $_ -PathType Container }
            Set-BuildEnvironment 'LIB' ((@($lib) + @($env:LIB)) -join ';')
            Set-BuildEnvironment 'INCLUDE' ((@($include) + @($env:INCLUDE)) -join ';')
            Set-BuildEnvironment 'WindowsSdkDir' ($sdk + '\')
            Set-BuildEnvironment 'WindowsSDKVersion' ($sdkVersion.Name + '\')
            Set-BuildEnvironment 'UniversalCRTSdkDir' ($sdk + '\')
            Set-BuildEnvironment 'UCRTVersion' $sdkVersion.Name
            Write-Host "Using project-local Windows SDK $($sdkVersion.Name)"
        }
    }

    if (!(Get-Command link.exe -ErrorAction SilentlyContinue)) {
        throw 'The Microsoft linker was not found after Visual Studio environment setup.'
    }
    if (!(Get-Command cargo.exe -ErrorAction SilentlyContinue)) {
        throw 'Cargo was not found. Install the Rust MSVC toolchain.'
    }

    $releaseProfile = $Mode -in @('release','release-test')
    if ($releaseProfile) {
        . (Join-Path $project 'scripts\release.ps1')
        if ($env:RUSTFLAGS -or $env:CARGO_ENCODED_RUSTFLAGS -or $env:CARGO_BUILD_TARGET) {
            throw 'Unset Rust flag/target overrides for a controlled native FTX release build.'
        }
        $metaJson = & cargo.exe metadata --locked --offline --no-deps --format-version=1
        if ($LASTEXITCODE -ne 0) { throw 'Cannot determine Cargo project metadata.' }
        $meta = $metaJson | ConvertFrom-Json
        $package = @($meta.packages | Where-Object { $_.name -ceq 'ftx' })
        if ($package.Count -ne 1) { throw 'Cannot identify the FTX package version.' }
        $rustInfo = @(& rustc.exe -vV)
        $hostTriple = ($rustInfo | Where-Object { $_ -match '^host: ' }) -replace '^host: ', ''
        if ($LASTEXITCODE -ne 0 -or $hostTriple -cne 'x86_64-pc-windows-msvc') {
            throw 'This release helper expects the native x64 Windows MSVC Rust toolchain.'
        }
        $sysroot = & rustc.exe --print sysroot
        if ($LASTEXITCODE -ne 0 -or !$sysroot) { throw 'Cannot determine Rust sysroot.' }
        $maps = Get-ReleasePathMap $project $meta.target_directory $sysroot
        $flags = @(Get-ReleaseRustFlags $maps)
        Set-BuildEnvironment 'CARGO_ENCODED_RUSTFLAGS' ($flags -join [char]31)
    }

    $cargoArguments = switch ($Mode) {
        'check' { @('check') }
        'test' { @('test') }
        'release-test' { @('test', '--release') }
        'debug' { @('build') }
        'release' { @('build', '--release') }
    }
    $cargoArguments = @($cargoArguments) + @('--locked')
    if (!$Online) {
        $cargoArguments += '--offline'
    }
    if ($Jobs -gt 0) {
        $cargoArguments += @('-j', "$Jobs")
    }
    if ($Mode -eq 'release') {
        # Use Cargo's executable field, not a guessed path or a stale target/release/ftx.exe.
        $exe = $null
        & cargo.exe @cargoArguments --bin ftx --message-format=json-render-diagnostics | ForEach-Object {
            $event = $_ | ConvertFrom-Json
            if ($event.reason -ceq 'compiler-artifact' -and $event.target.name -ceq 'ftx' -and
                $event.target.kind -contains 'bin' -and $event.executable) { $exe = $event.executable }
        }
    } else { & cargo.exe @cargoArguments }
    if ($LASTEXITCODE -ne 0) {
        throw "Cargo $Mode failed (exit code $LASTEXITCODE)."
    }

    if ($Mode -eq 'release') {
        $nativeBin = Join-Path $meta.target_directory 'release\ftx.exe'
        if (!$exe -or ![IO.File]::Exists($exe) -or ([IO.Path]::GetFullPath($exe) -ne [IO.Path]::GetFullPath($nativeBin))) {
            throw 'Expected the native x64 FTX binary; check Cargo target/configuration overrides.'
        }
        $private = @($maps.Keys)
        if ($env:USERNAME) { $private += @('/' + $env:USERNAME + '/') }
        Assert-ReleasePathsAbsent $exe $private
        $cargoVersion = & cargo.exe --version
        if ($LASTEXITCODE -ne 0) { throw 'Cannot record Cargo version.' }
        $settings = [ordered]@{
            target = $hostTriple; profile = 'release'; rustc = $rustInfo[0]; cargo = $cargoVersion
            windows_sdk = ([string]$env:WindowsSDKVersion).TrimEnd('\')
            msvc = ([string]$env:VCToolsVersion).TrimEnd('\'); locked = $true
            offline = !$Online; jobs = $(if ($Jobs -gt 0) { $Jobs } else { 'auto' })
            cargo_lock_sha256 = (Get-FileHash (Join-Path $project 'Cargo.lock') -Algorithm SHA256).Hash
            path_remap = $true; linker_reproducible = $true
        }
        Write-ReleaseRecord $exe $package[0].version $settings (Join-Path $project 'README.md')
        Write-Host 'Verified EXE, refreshed release-manifest.json and README.'
    }
}
finally {
    foreach ($name in $previous.Keys) {
        [Environment]::SetEnvironmentVariable($name, $previous[$name], 'Process')
    }
    Pop-Location
}