# Builds the patched JavaScriptCore for Windows x64 (MSVC ABI, clang-cl) that
# pyro-jsc-sys links into pyro.exe: one static archive, lib/JavaScriptCore.lib,
# holding JavaScriptCore, its JIT subtarget objects, and WTF (Windows JSCOnly
# uses system malloc, not bmalloc). ICU libraries and DLLs are staged beside it
# under lib/ and bin/.
#
# Inputs: crates/pyro-jsc-sys/webkit/REVISION and
# crates/pyro-jsc-sys/webkit/patches/*.patch.
#
# Requires: Visual Studio Build Tools (x64 dev env), clang-cl, llvm-lib (or
# lib.exe), cmake, ninja, ruby, perl, python3, git, and ICU_ROOT (e.g. from
# vcpkg `icu:x64-windows`).
#
# Environment:
#   PYRO_JSC_CACHE   artifact root (default %LOCALAPPDATA%\pyro\jsc)
#   PYRO_WEBKIT_SRC  WebKit checkout (default <cache parent>\webkit-src)
#   PYRO_JSC_BUILD   ninja build dir (default <cache parent>\webkit-build)
#   ICU_ROOT         ICU prefix containing include/ and lib/ (and bin/ for DLLs)
#   JOBS             parallel jobs (default: NUMBER_OF_PROCESSORS)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$inputs = Join-Path $root 'crates\pyro-jsc-sys\webkit'
$rev = (Get-Content (Join-Path $inputs 'REVISION') -Raw).Trim()

$defaultCache = Join-Path $env:LOCALAPPDATA 'pyro\jsc'
$cache = if ($env:PYRO_JSC_CACHE) { $env:PYRO_JSC_CACHE } else { $defaultCache }
$cacheParent = Split-Path -Parent $cache
$src = if ($env:PYRO_WEBKIT_SRC) { $env:PYRO_WEBKIT_SRC } else { Join-Path $cacheParent 'webkit-src' }
$build = if ($env:PYRO_JSC_BUILD) { $env:PYRO_JSC_BUILD } else { Join-Path $cacheParent 'webkit-build' }
$jobs = if ($env:JOBS) { $env:JOBS } else { $env:NUMBER_OF_PROCESSORS }

# Match scripts/jsc/build.sh: sha256 over concatenated sorted patches/*.patch.
$patchFiles = Get-ChildItem (Join-Path $inputs 'patches\*.patch') | Sort-Object Name
$sha = [System.Security.Cryptography.SHA256]::Create()
$ms = New-Object System.IO.MemoryStream
foreach ($p in $patchFiles) {
    $bytes = [System.IO.File]::ReadAllBytes($p.FullName)
    $ms.Write($bytes, 0, $bytes.Length)
}
$hashBytes = $sha.ComputeHash($ms.ToArray())
$patchHash = ([System.BitConverter]::ToString($hashBytes) -replace '-', '').ToLowerInvariant().Substring(0, 12)
$ms.Dispose()
$sha.Dispose()

$out = Join-Path $cache "$($rev.Substring(0, 12))-$patchHash"
if (Test-Path (Join-Path $out 'lib\JavaScriptCore.lib')) {
    Write-Host "up to date: $out"
    exit 0
}

foreach ($tool in @('cmake', 'ninja', 'clang-cl', 'ruby', 'perl', 'python', 'git')) {
    if (-not (Get-Command $tool -ErrorAction SilentlyContinue)) {
        throw "missing required tool: $tool"
    }
}

$icuRoot = $env:ICU_ROOT
if (-not $icuRoot -or -not (Test-Path $icuRoot)) {
    throw "ICU_ROOT must point to an ICU installation (e.g. vcpkg installed/x64-windows)"
}

# Sparse, blobless WebKit checkout matching scripts/jsc/build.sh.
if (-not (Test-Path (Join-Path $src '.git'))) {
    New-Item -ItemType Directory -Force -Path $src | Out-Null
    & git -C $src init -q
    & git -C $src remote add origin https://github.com/WebKit/WebKit.git
    & git -C $src sparse-checkout set --no-cone `
        '/*' '!/LayoutTests/' '!/JSTests/' '!/PerformanceTests/' `
        '!/Websites/' '!/ManualTests/' '!/Source/WebCore/' '!/Source/WebKit/' '!/Source/WebKitLegacy/' `
        '!/Source/ThirdParty/ANGLE/' '!/Source/ThirdParty/libwebrtc/' '!/Tools/' '/Tools/Scripts/' `
        '/Tools/jsc/' '/Tools/CMakeLists.txt'
}

& git -C $src cat-file -e "$rev^{commit}" 2>$null
if ($LASTEXITCODE -ne 0) {
    & git -C $src fetch --depth 1 --filter=blob:none origin $rev
    if ($LASTEXITCODE -ne 0) { throw "git fetch failed" }
}
& git -C $src checkout -q -f $rev
if ($LASTEXITCODE -ne 0) { throw "git checkout failed" }
& git -C $src clean -fdq Source
foreach ($p in $patchFiles) {
    & git -C $src apply --whitespace=nowarn $p.FullName
    if ($LASTEXITCODE -ne 0) { throw "git apply failed for $($p.Name)" }
}

$rubyBin = (Get-Command ruby).Source
$perlBin = (Get-Command perl).Source
$cmakeArgs = @(
    '-G', 'Ninja',
    '-S', $src,
    '-B', $build,
    '-DPORT=JSCOnly',
    '-DCMAKE_BUILD_TYPE=Release',
    '-DCMAKE_C_COMPILER=clang-cl',
    '-DCMAKE_CXX_COMPILER=clang-cl',
    "-DRuby_EXECUTABLE=$rubyBin",
    "-DPERL_EXECUTABLE=$perlBin",
    "-DICU_ROOT=$icuRoot",
    '-DENABLE_STATIC_JSC=ON',
    '-DDEVELOPER_MODE=OFF',
    '-DENABLE_TOOLS=OFF'
)
& cmake @cmakeArgs
if ($LASTEXITCODE -ne 0) { throw "cmake configure failed" }

# Discover JavaScriptCoreJIT and LowLevelInterpreterLib object targets from
# build.ninja (Ninja emits backslashes on Windows).
$allTargets = & ninja -C $build -t targets all
if ($LASTEXITCODE -ne 0) { throw "ninja -t targets failed" }
$jitObjects = @()
foreach ($line in $allTargets) {
    if ($line -match '^(Source[/\\]JavaScriptCore[/\\]CMakeFiles[/\\](?:JavaScriptCoreJIT|LowLevelInterpreterLib)\.dir[/\\].*\.obj): ') {
        $jitObjects += $Matches[1]
    }
}
if ($jitObjects.Count -eq 0) {
    throw "no JavaScriptCoreJIT/LowLevelInterpreterLib objects found in $build/build.ninja"
}

& ninja -C $build -j $jobs JavaScriptCore WTF bmalloc @jitObjects
if ($LASTEXITCODE -ne 0) { throw "ninja build failed" }

foreach ($piece in @('JavaScriptCore.lib', 'WTF.lib', 'bmalloc.lib')) {
    if (-not (Test-Path (Join-Path $build "lib\$piece"))) {
        throw "missing $piece under $build\lib"
    }
}

$tmp = "$out.tmp"
if (Test-Path $tmp) { Remove-Item -Recurse -Force $tmp }
New-Item -ItemType Directory -Force -Path (Join-Path $tmp 'lib'), (Join-Path $tmp 'bin'), (Join-Path $tmp 'inputs\patches') | Out-Null
Copy-Item (Join-Path $inputs 'REVISION') (Join-Path $tmp 'inputs\')
Copy-Item (Join-Path $inputs 'patches\*.patch') (Join-Path $tmp 'inputs\patches\')

# Merge JavaScriptCore.lib, JavaScriptCoreJIT/LowLevelInterpreterLib .obj files, WTF.lib, and bmalloc.lib into one static archive.
$libTool = if (Get-Command 'llvm-lib' -ErrorAction SilentlyContinue) { 'llvm-lib' } else { 'lib.exe' }
$mergedOut = Join-Path $tmp 'lib\JavaScriptCore.lib'
$rsp = Join-Path $build 'pyro-jsc-merge.rsp'
$rspLines = @("/OUT:$mergedOut", 'lib/JavaScriptCore.lib', 'lib/WTF.lib', 'lib/bmalloc.lib') + $jitObjects
[System.IO.File]::WriteAllLines($rsp, $rspLines)

Push-Location $build
try {
    & $libTool "@$rsp"
    if ($LASTEXITCODE -ne 0) { throw "$libTool merge failed" }
} finally {
    Pop-Location
}

# Stage ICU import libs and runtime DLLs beside the archive so pyro-jsc-sys and
# the Windows release bundler find them in one directory.
foreach ($libName in @('icuuc.lib', 'icuin.lib', 'icudt.lib')) {
    $candidate = Join-Path $icuRoot "lib\$libName"
    if (Test-Path $candidate) {
        Copy-Item $candidate (Join-Path $tmp 'lib\')
    }
}
$icuBin = Join-Path $icuRoot 'bin'
if (Test-Path $icuBin) {
    Get-ChildItem $icuBin -Filter 'icu*.dll' | ForEach-Object {
        Copy-Item $_.FullName (Join-Path $tmp 'bin\')
    }
}

if (Test-Path $out) { Remove-Item -Recurse -Force $out }
Move-Item $tmp $out
Write-Host "built: $out ($($jitObjects.Count) JIT objects)"
