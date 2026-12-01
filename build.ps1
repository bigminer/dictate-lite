# Builds dictate-rust with the CUDA backend.
# Usage: pwsh -File build.ps1 [cargo args, default: build --release]
#
# Needs: rustup, Visual Studio 2022 with C++ (provides cl, CMake, Ninja),
# the NVIDIA CUDA Toolkit, and libclang (see README "Building").
$ErrorActionPreference = 'Stop'

$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (-not $vs) { throw 'Visual Studio with the C++ workload was not found.' }
Import-Module (Join-Path $vs 'Common7\Tools\Microsoft.VisualStudio.DevShell.dll')
Enter-VsDevShell -VsInstallPath $vs -SkipAutomaticLocation -DevCmdArguments '-arch=x64 -host_arch=x64' | Out-Null

$env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"
# The VS generator needs CUDA's MSBuild integration; Ninja only needs nvcc.
$env:CMAKE_GENERATOR = 'Ninja'
if (-not $env:LIBCLANG_PATH) {
    $found = Get-ChildItem "$env:LOCALAPPDATA\dictate-rust\libclang" -Recurse -Filter libclang.dll -ErrorAction SilentlyContinue |
        Select-Object -First 1
    if ($found) { $env:LIBCLANG_PATH = $found.DirectoryName }
}
if (-not $env:LIBCLANG_PATH) { throw 'libclang.dll not found. Set LIBCLANG_PATH (see README "Building").' }

Set-Location $PSScriptRoot
if ($args.Count -eq 0) { cargo build --release } else { cargo @args }
exit $LASTEXITCODE
