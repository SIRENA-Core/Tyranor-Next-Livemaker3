param(
    [switch]$Release,
    [switch]$AllAbis
)
$ErrorActionPreference = 'Stop'
Push-Location (Join-Path $PSScriptRoot '..')
try {
    $sdk = if ($env:ANDROID_HOME) { $env:ANDROID_HOME } elseif ($env:ANDROID_SDK_ROOT) { $env:ANDROID_SDK_ROOT } else { $null }
    if (-not $sdk) { throw 'Set ANDROID_HOME or ANDROID_SDK_ROOT to an installed Android SDK.' }

    $ndk = if ($env:ANDROID_NDK_HOME) { $env:ANDROID_NDK_HOME } elseif ($env:ANDROID_NDK_ROOT) { $env:ANDROID_NDK_ROOT } else { $null }
    if (-not $ndk) {
        $ndkRoot = Join-Path $sdk 'ndk'
        if (-not (Test-Path $ndkRoot)) { throw "No NDK directory found under $ndkRoot" }
        $latest = Get-ChildItem -Directory $ndkRoot | Sort-Object Name | Select-Object -Last 1
        if (-not $latest) { throw "No NDK versions installed under $ndkRoot" }
        $ndk = $latest.FullName
    }
    $ndkBin = Join-Path $ndk 'toolchains\llvm\prebuilt\windows-x86_64\bin'
    if (-not (Test-Path $ndkBin)) { throw "NDK LLVM toolchain not found at $ndkBin" }

    $installedTargets = @(& rustup target list --installed)
    $abiSpecs = @(
        @{ Target = 'aarch64-linux-android'; Abi = 'arm64-v8a'; Clang = 'aarch64-linux-android30-clang.cmd'; Required = $true },
        @{ Target = 'x86_64-linux-android'; Abi = 'x86_64'; Clang = 'x86_64-linux-android30-clang.cmd'; Required = [bool]$AllAbis }
    )

    $profileDir = if ($Release) { 'release' } else { 'debug' }
    $stripTool = Join-Path $ndkBin 'llvm-strip.exe'

    foreach ($spec in $abiSpecs) {
        if ($installedTargets -notcontains $spec.Target) {
            if ($spec.Required) {
                throw "Missing Rust target $($spec.Target). Install it with: rustup target add $($spec.Target)"
            }
            Write-Host "Skipping optional ABI $($spec.Abi) (Rust target $($spec.Target) not installed)"
            continue
        }
        $linker = Join-Path $ndkBin $spec.Clang
        if (-not (Test-Path $linker)) { throw "NDK linker not found: $linker" }
        $cargoVar = ($spec.Target.ToUpper() -replace '-', '_')
        $env:CARGO_TARGET_DIR = $null
        Set-Item -Path "env:CARGO_TARGET_${cargoVar}_LINKER" -Value $linker
        Set-Item -Path "env:CARGO_TARGET_${cargoVar}_RUSTFLAGS" -Value '-C link-arg=-Wl,-z,max-page-size=16384'

        $buildArgs = @('build', '--locked', '--lib', '--target', $spec.Target, '-j', '2')
        if ($Release) { $buildArgs += '--release' }
        & cargo @buildArgs
        if ($LASTEXITCODE -ne 0) { throw "Native Android build failed for $($spec.Target)" }

        $outDir = Join-Path 'android\app\src\main\jniLibs' $spec.Abi
        New-Item -ItemType Directory -Force -Path $outDir | Out-Null
        $srcSo = Join-Path "target\$($spec.Target)\$profileDir" 'liblivemaker_android.so'
        $dstSo = Join-Path $outDir 'liblivemaker_android.so'
        if ($Release -and (Test-Path $stripTool)) {
            & $stripTool --strip-unneeded -o $dstSo $srcSo
            if ($LASTEXITCODE -ne 0) { throw "llvm-strip failed for $($spec.Abi)" }
        } else {
            Copy-Item -Force $srcSo $dstSo
        }
        Write-Host "Staged $dstSo"
    }

    $gradleArgs = @('-p', 'android', 'assembleDebug', 'assembleRelease', '--no-daemon', '--max-workers=2')
    if ($AllAbis) { $gradleArgs += '-PrequireAllAbis=true' }
    & .\gradlew.bat @gradleArgs
    if ($LASTEXITCODE -ne 0) { throw 'Android APK build failed' }
} finally {
    Pop-Location
}
