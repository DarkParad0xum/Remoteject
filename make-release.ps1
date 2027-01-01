<#
Builds the packages of a release into release\<version>:

    Remoteject-<version>-windows-x64-portable.zip          folder Remoteject with the program and its texts
    Remoteject-<version>-windows-x64-user.msi              for a single user, no admin rights needed
    Remoteject-<version>-windows-x64-system.msi            for all users
    Remoteject-Server-<version>-windows-x64-portable.zip   the server, also as user.msi and system.msi (Windows service)
    Remoteject-Server-<version>-docker.zip                 sources for docker compose up -d --build
    update.json                                            version and checksums, signed, read by the built-in updater
    SHA256SUMS.txt

    pwsh -File make-release.ps1

The MSI need WiX 5 (NuGet packages wix and WixToolset.Firewall.wixext 5.0.2, unpacked): set REMOTEJECT_WIX to the folder that contains
"wix" and "wixtoolset.firewall.wixext". update.json needs the private key for UPDATE_KEY in src\edition.rs: set REMOTEJECT_SIGN_KEY to
the file. A new pair comes from "Remoteject.exe --update-keygen <file>". The key must never end up in the repository.
Without WiX there are no MSI, and without MSI or key no update.json. The server then hands out no updates.
#>
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
$utf8 = [Text.UTF8Encoding]::new($false)

$version = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"(.+)"' | Select-Object -First 1).Matches.Groups[1].Value
if (-not (Select-String -Path CHANGELOG.md -Pattern "^## $([regex]::Escape($version)) \(" -Quiet)) { throw "CHANGELOG.md has no section for $version." }
foreach ($f in 'server\Cargo.toml', 'server\manager\Cargo.toml') {
    if (-not (Select-String -Path $f -Pattern "^version = `"$([regex]::Escape($version))`"" -Quiet)) { throw "$f has another version than $version." }
}

$cargo = (Get-Command cargo -ErrorAction Ignore).Source
if (-not $cargo) { $cargo = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe' }
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $PSScriptRoot 'target' }
# Paths of this computer do not belong into the exe
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$rustup = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { Join-Path $env:USERPROFILE '.rustup' }
$env:CARGO_ENCODED_RUSTFLAGS = @("--remap-path-prefix=$PSScriptRoot=remoteject", "--remap-path-prefix=$cargoHome=cargo", "--remap-path-prefix=$rustup=rustup", '-Ctarget-feature=+crt-static') -join [char]0x1f
try {
    & $cargo test --workspace --release --locked
    if ($LASTEXITCODE) { throw 'The tests failed.' }
    & $cargo build --workspace --release --locked
    if ($LASTEXITCODE) { throw 'The build failed.' }
}
finally { Remove-Item Env:CARGO_ENCODED_RUSTFLAGS }
$exe = Join-Path $target 'release\Remoteject.exe'

$dist = Join-Path $PSScriptRoot "release\$version"
$stage = Join-Path $PSScriptRoot 'release\stage'
$app = Join-Path $stage 'Remoteject'
$server = Join-Path $stage 'Remoteject-Server'
$docker = Join-Path $stage 'docker\Remoteject-Server'
foreach ($d in $dist, $stage) { if (Test-Path $d) { Remove-Item $d -Recurse -Force } }
New-Item -ItemType Directory -Force $dist, $app, $server, "$server\client", $docker | Out-Null

$wix = if ($env:REMOTEJECT_WIX) { Join-Path $env:REMOTEJECT_WIX 'wix\tools\net6.0\any\wix.dll' }
if ($wix -and -not (Test-Path $wix)) { $wix = $null }
if (-not $wix) { Write-Warning 'WiX not found (REMOTEJECT_WIX), no MSI.' }
function Build-Msi([string]$source, [string]$folder, [string]$base, [string[]]$more) {
    if (-not $wix) { return }
    $env:DOTNET_ROLL_FORWARD = 'Major'
    foreach ($scope in 'perUser', 'perMachine') {
        $msi = "$dist\$base-$(if ($scope -eq 'perUser') { 'user' } else { 'system' }).msi"
        & dotnet $wix build "installer\$source" @more -arch x64 -d "Version=$version" -d "Scope=$scope" -d "Src=$folder" -d "Icon=$PSScriptRoot\assets\remoteject.ico" -o $msi
        if ($LASTEXITCODE) { throw "$base ($scope): the MSI could not be built." }
        Remove-Item ([IO.Path]::ChangeExtension($msi, '.wixpdb')) -ErrorAction Ignore
    }
}

# The program
Copy-Item $exe, CHANGELOG.md, SECURITY.txt, SICHERHEIT.txt $app
[IO.File]::WriteAllText("$app\MANUAL.txt", (Get-Content MANUAL.txt -Raw).Replace('@VERSION@', $version), $utf8)
[IO.File]::WriteAllText("$app\LIESMICH.txt", ((Get-Content LIESMICH.txt -Raw) -replace '^Remoteject \S+', "Remoteject $version"), $utf8)
$licenses = "# Remoteject and Frameject", (Get-Content LICENSE -Raw).TrimEnd(),
    '# Renderer', "From egui_software_backend by DGriffin91, https://github.com/DGriffin91/egui_software_backend, MIT or Apache-2.0.",
    (Get-Content vendor\frameject\src\render\LICENSE-MIT -Raw).TrimEnd(),
    '# Font Jost', (Get-Content vendor\frameject\assets\jost\OFL.txt -Raw).TrimEnd(),
    (Get-Content assets\LICENSES.txt -Raw)
[IO.File]::WriteAllText("$app\LICENSES.txt", ($licenses -join "`n`n"), $utf8)
$base = "Remoteject-$version-windows-x64"
Compress-Archive -Path $app -DestinationPath "$dist\$base-portable.zip"
Build-Msi 'remoteject.wxs' $app $base @()

# Signature over the exe and the system.msi, for GitHub and for the server
$signed = $false
if ($env:REMOTEJECT_SIGN_KEY -and $wix) {
    # A window program: without -Wait PowerShell would not wait for it
    $sign = Start-Process $exe -ArgumentList '--update-sign', "`"$app\Remoteject.exe`"", "`"$dist\$base-system.msi`"", "`"$env:REMOTEJECT_SIGN_KEY`"", $version, "`"$dist\update.json`"" -Wait -PassThru -NoNewWindow
    if ($sign.ExitCode -or -not (Test-Path "$dist\update.json")) { throw "update.json could not be written: $(Get-Content "$dist\update.json.error.txt" -Raw -ErrorAction Ignore)" }
    $signed = $true
}
else { Write-Warning 'No key (REMOTEJECT_SIGN_KEY) or no MSI, no update.json.' }

# The server, with the program files it hands out as an update
Copy-Item (Join-Path $target 'release\remoteject-server.exe'), (Join-Path $target 'release\Remoteject-Server-Manager.exe'), CHANGELOG.md, MANUAL-SERVER.txt, LIESMICH-SERVER.txt $server
[IO.File]::WriteAllText("$server\LICENSES.txt", "# Remoteject`n`n" + (Get-Content LICENSE -Raw).TrimEnd() + "`n`n" + (Get-Content server\LICENSES.txt -Raw).TrimEnd() + "`n`n# Remoteject-Server-Manager.exe`n`n" + (($licenses | Select-Object -Skip 2 -First 5) -join "`n`n") + "`n`n" + (Get-Content server\manager\LICENSES.txt -Raw), $utf8)
foreach ($f in 'Dockerfile', 'docker-compose.yml', '.dockerignore', 'MANUAL-SERVER.txt', 'LIESMICH-SERVER.txt', 'CHANGELOG.md', 'LICENSE', 'Cargo.toml', 'Cargo.lock', 'build.rs') { Copy-Item $f $docker }
foreach ($f in git ls-files src server vendor) {
    New-Item -ItemType Directory -Force (Split-Path "$docker\$f") | Out-Null
    Copy-Item -LiteralPath $f -Destination "$docker\$f"
}
if ($signed) {
    foreach ($d in "$server\client", "$docker\server\client") {
        Copy-Item "$dist\update.json", "$app\Remoteject.exe" $d
        Copy-Item "$dist\$base-system.msi" "$d\Remoteject-system.msi"
    }
    Build-Msi 'remoteject-server.wxs' $server "Remoteject-Server-$version-windows-x64" @('-ext', (Join-Path $env:REMOTEJECT_WIX 'wixtoolset.firewall.wixext\wixext5\WixToolset.Firewall.wixext.dll'))
}
Compress-Archive -Path $server -DestinationPath "$dist\Remoteject-Server-$version-windows-x64-portable.zip"
Compress-Archive -Path $docker -DestinationPath "$dist\Remoteject-Server-$version-docker.zip"
Remove-Item $stage -Recurse -Force

$sums = Get-ChildItem $dist -File | Sort-Object Name | ForEach-Object { '{0}  {1}' -f (Get-FileHash $_.FullName).Hash.ToLower(), $_.Name }
[IO.File]::WriteAllText("$dist\SHA256SUMS.txt", ($sums -join "`n") + "`n", $utf8)
Get-ChildItem $dist | Select-Object Name, Length
