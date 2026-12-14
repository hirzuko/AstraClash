$ErrorActionPreference = 'Stop'
Set-Location (Split-Path -Parent $PSScriptRoot)
$base = Join-Path $PWD 'target/sanitized'
$oldTarget = $env:CARGO_TARGET_DIR
$oldFlags = $env:RUSTFLAGS
try {
    $env:CARGO_TARGET_DIR = $base
    $env:RUSTFLAGS = "--remap-path-prefix=$PWD=/build/AstraClash --remap-path-prefix=$($PWD.Path.Replace('\','/'))=/build/AstraClash"
    cargo build --locked --release --workspace -j 6
    if ($LASTEXITCODE) {throw 'Build failed'}
} finally {
    $env:CARGO_TARGET_DIR = $oldTarget
    $env:RUSTFLAGS = $oldFlags
}
$stage = Join-Path $base 'AstraClash-v0.1.0-beta.2-windows-x64'
$setup = Join-Path $base 'AstraClash-v0.1.0-beta.2-windows-x64-Setup.exe'
$zip = Join-Path $base 'AstraClash-v0.1.0-beta.2-windows-x64-Portable.zip'
$names = @('astraclash.exe','astraclash-tray.exe','astraclash-service.exe','astraclashctl.exe','astraclashd.exe')
New-Item -ItemType Directory -Force -Path $stage | Out-Null
foreach ($name in $names) {
    Copy-Item -LiteralPath (Join-Path $base "release/$name") -Destination $stage
}
$core = Join-Path $PWD 'target/core/mihomo-windows-amd64-v1.exe'
if ((Get-FileHash -LiteralPath $core).Hash -ne '91252A65F22B21FE9185872F38B58E793C994BD2A3749DF2327612C827EEF292') { throw 'Expected upstream Windows x64 v1 core 1.19.35' }
Copy-Item -LiteralPath 'LICENSE','README.md','README.ru.md' -Destination $stage
Copy-Item -LiteralPath $core -Destination (Join-Path $stage 'mihomo.exe')
$env:ASTRA_PACKAGE = $stage
$brand = Get-ChildItem -Path "$base/release" -Filter brand.res -Recurse | Sort-Object LastWriteTime -Descending | Select-Object -First 1
if (!$brand) { throw 'Missing icon resource' }
rustc --edition 2024 "--remap-path-prefix=$PWD=/build/AstraClash" -O -C strip=symbols -C "link-arg=$($brand.FullName)" packaging/setup.rs -o $setup
if ($LASTEXITCODE) {throw 'Setup build failed'}
$names += 'mihomo.exe','LICENSE','README.md','README.ru.md'
$flag = Join-Path $base 'portable.flag'
Set-Content -LiteralPath $flag -Value 'AstraClash' -Encoding ascii
$files = @($names | ForEach-Object {Join-Path $stage $_})
Compress-Archive -LiteralPath ($files + $flag) -DestinationPath $zip -Force
$test = Join-Path $base ("verify-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $test | Out-Null
$proc = Start-Process -FilePath $setup -ArgumentList '--extract', ('"' + $test + '\setup"') -WindowStyle Hidden -Wait -PassThru
if ($proc.ExitCode) {throw 'Extraction failed'}
Expand-Archive -LiteralPath $zip -DestinationPath "$test/portable"
foreach ($path in $files) {
    $expected = (Get-FileHash -LiteralPath $path).Hash
    $name = Split-Path -Leaf $path
    foreach ($kind in 'setup','portable') {
        if ((Get-FileHash -LiteralPath "$test/$kind/$name").Hash -ne $expected) {throw "Mismatch: $name"}
    }
}
if (!(Test-Path -LiteralPath "$test/portable/portable.flag") -or (Test-Path -LiteralPath "$test/setup/portable.flag")) { throw 'Incorrect portable mode' }
Get-FileHash -LiteralPath $setup,$zip | ForEach-Object { "$($_.Hash.ToLowerInvariant())  $(Split-Path -Leaf $_.Path)" } | Set-Content -Encoding ascii -LiteralPath (Join-Path $base 'SHA256SUMS.txt')
Get-Item $setup,$zip | Select-Object Name,Length
