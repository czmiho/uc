# Builds the program and packs it into target\dist\ultimatecommander-<version>-windows-x86_64.zip,
# and into ultimatecommander-plugins-<version>-windows.zip only the helpers for plugins of
# Total Commander, which few people need and some antivirus programs suspect.
# Needs python for the licences of the libraries.
$ErrorActionPreference = 'Stop'
Set-Location "$PSScriptRoot\..\.."
$dist = "$PWD\target\dist"

# With the C runtime inside, it starts also where nobody installed the one of Visual C++.
$env:RUSTFLAGS = '-C target-feature=+crt-static'
cargo build --profile dist --locked --target x86_64-pc-windows-msvc --target-dir target\windows -p uc-app
if ($LASTEXITCODE) { exit 1 }
& "$PSScriptRoot\plugin-host.ps1"
if ($LASTEXITCODE) { exit 1 }
$built = 'target\windows\x86_64-pc-windows-msvc\dist'

$dir = "$dist\Ultimate Commander"
if (Test-Path $dir) { Remove-Item -Recurse $dir }
New-Item -ItemType Directory -Force $dir | Out-Null
Copy-Item "$built\uc.exe", LICENSE, LICENSE-GPL-3.0 $dir
Copy-Item -Recurse "$built\manual" $dir
# Through cmd, because PowerShell would write it in another encoding.
cmd /c "python packaging\third-party.py x86_64-pc-windows-msvc > `"$dir\THIRD-PARTY.txt`""
if ($LASTEXITCODE) { exit 1 }

$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.*)"').Matches[0].Groups[1].Value
$zip = "$dist\ultimatecommander-$version-windows-x86_64.zip"
Compress-Archive -Force -Path $dir -DestinationPath $zip

# To be unpacked next to uc.exe, so the licences must not meet those of the program.
$helpers = "$dist\plugins"
if (Test-Path $helpers) { Remove-Item -Recurse $helpers }
$licences = "$helpers\uc-plugin-host licences"
New-Item -ItemType Directory -Force $licences | Out-Null
Copy-Item target\plugin-host\uc-plugin-host.exe, target\plugin-host\uc-plugin-host32.exe $helpers
Copy-Item "$dir\LICENSE", "$dir\LICENSE-GPL-3.0", "$dir\THIRD-PARTY.txt" $licences
$plugins = "$dist\ultimatecommander-plugins-$version-windows.zip"
Compress-Archive -Force -Path "$helpers\*" -DestinationPath $plugins
Get-Item $zip, $plugins
