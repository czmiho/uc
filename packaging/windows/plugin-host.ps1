# Builds the helpers that load plugins of Total Commander, for both kinds of
# plugins, into target\plugin-host. The packages for Linux take them too.
$ErrorActionPreference = 'Stop'
Set-Location "$PSScriptRoot\..\.."
$env:RUSTFLAGS = '-C target-feature=+crt-static'
$out = 'target\plugin-host'
New-Item -ItemType Directory -Force $out | Out-Null
foreach ($t in @('x86_64', ''), @('i686', '32')) {
    $target = "$($t[0])-pc-windows-msvc"
    rustup target add $target
    if ($LASTEXITCODE) { exit 1 }
    cargo build --profile dist --locked --target $target --target-dir target\windows -p uc-plugin --bins
    if ($LASTEXITCODE) { exit 1 }
    Copy-Item "target\windows\$target\dist\uc-plugin-host.exe" "$out\uc-plugin-host$($t[1]).exe"
}
