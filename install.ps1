# Install ter, the command line tool for TER Learn, from its newest
# release on GitHub. Needs no Rust. In PowerShell:
#
#   powershell -ExecutionPolicy Bypass -c "irm https://raw.githubusercontent.com/theembeddedrustacean/ter-cli/main/install.ps1 | iex"
#
# It downloads the archive for this machine, checks it against the
# release's SHA-256 file, and puts ter.exe in %USERPROFILE%\.ter\bin. It
# needs no administrator rights and does not change your PATH: when the
# folder is not on it, it prints the command that adds it.
#
# Settings, all optional:
#   TER_VERSION       the release to install (0.1.15), not the newest
#   TER_INSTALL_DIR   where ter.exe goes, not %USERPROFILE%\.ter\bin
#   TER_RELEASES_URL  where the releases are, not
#                     https://github.com/theembeddedrustacean/ter-cli/releases

& {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'
    # Windows PowerShell 5.1 may not offer TLS 1.2 by itself.
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

    function Fail($message) {
        Write-Host "ter install: $message" -ForegroundColor Red
        throw "ter was not installed."
    }

    # No release to download: say why, then the way that always works.
    function NoRelease($message) {
        Write-Host "ter install: $message" -ForegroundColor Red
        Write-Host ''
        Write-Host 'There is no ready-made ter to download here. Install it with Rust instead:'
        Write-Host '  1. Get Rust from https://rustup.rs, then open a new terminal.'
        Write-Host "  2. Run: $cargoLine"
        throw "ter was not installed."
    }

    $releases = if ($env:TER_RELEASES_URL) { $env:TER_RELEASES_URL.TrimEnd('/') } else { 'https://github.com/theembeddedrustacean/ter-cli/releases' }
    $cargoLine = 'cargo +stable install ter-cli --locked'

    $arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
    switch ($arch) {
        'AMD64' { }
        # Windows 11 on Arm runs x64 programs.
        'ARM64' { Write-Host 'This is Windows on Arm: installing the x64 ter, which Windows runs in emulation.' }
        default { Fail "there is no prebuilt ter for $arch. With Rust installed (https://rustup.rs), run: $cargoLine" }
    }
    $target = 'x86_64-pc-windows-msvc'

    if ($env:TER_VERSION) {
        $version = $env:TER_VERSION.TrimStart('v')
        $from = "$releases/download/v$version"
    } else {
        # The newest release's version, from where GitHub's "latest"
        # redirects to: .../releases/tag/v0.1.15.
        $request = [Net.WebRequest]::Create("$releases/latest")
        $request.AllowAutoRedirect = $false
        $request.Method = 'HEAD'
        try {
            $response = $request.GetResponse()
            $location = $response.Headers['Location']
            $response.Close()
        } catch {
            NoRelease "could not find the newest release at $releases/latest ($($_.Exception.Message))"
        }
        $tag = ($location -split '/')[-1]
        if ($tag -notmatch '^v[0-9]') { NoRelease "could not find the newest release at $releases/latest" }
        $version = $tag.Substring(1)
        $from = "$releases/latest/download"
    }
    $asset = "ter-$version-$target.zip"
    $dir = if ($env:TER_INSTALL_DIR) { $env:TER_INSTALL_DIR } else { Join-Path $HOME '.ter\bin' }

    $tmp = Join-Path ([IO.Path]::GetTempPath()) ("ter-install-" + [Guid]::NewGuid())
    New-Item -ItemType Directory -Path $tmp | Out-Null
    try {
        $zip = Join-Path $tmp $asset
        Write-Host "Downloading $from/$asset"
        try {
            Invoke-WebRequest -UseBasicParsing -Uri "$from/$asset" -OutFile $zip
            Invoke-WebRequest -UseBasicParsing -Uri "$from/$asset.sha256" -OutFile "$zip.sha256"
        } catch {
            NoRelease "could not download $from/$asset ($($_.Exception.Message))"
        }

        $sums = ((Get-Content -Raw "$zip.sha256").Trim() -split '\s+')
        $want = $sums[0].ToLower()
        if ($sums.Count -gt 1 -and $sums[1].TrimStart('*') -ne $asset) {
            Fail "refused: the checksum file is for $($sums[1]), not $asset. Nothing was installed."
        }
        $got = (Get-FileHash -Algorithm SHA256 $zip).Hash.ToLower()
        if ($want.Length -ne 64 -or $got -ne $want) {
            Fail "refused: $asset is not the file the release lists (SHA-256 $got, the release says $want). Nothing was installed."
        }
        Write-Host "Checked its SHA-256: $got"

        Expand-Archive -Path $zip -DestinationPath $tmp -Force
        $new = Join-Path $tmp "ter-$version-$target\ter.exe"
        if (-not (Test-Path $new)) { Fail "$asset holds no ter-$version-$target\ter.exe. Nothing was installed." }
        $said = (& $new --version 2>$null | Out-String).Trim()
        if ($said -ne "ter $version" -and -not $said.StartsWith("ter $version ")) {
            Fail "the downloaded ter does not run here as ter $version (it says: $said). Nothing was installed."
        }

        New-Item -ItemType Directory -Force -Path $dir | Out-Null
        $exe = Join-Path $dir 'ter.exe'
        $aside = Join-Path $dir 'ter.old.exe'
        if (Test-Path $aside) { Remove-Item -Force $aside -ErrorAction SilentlyContinue }
        # A ter that is running cannot be overwritten, but can be renamed.
        if (Test-Path $exe) { Move-Item -Force $exe $aside }
        Copy-Item $new $exe
        if (Test-Path $aside) { Remove-Item -Force $aside -ErrorAction SilentlyContinue }
        $note = '{"installed_by": "install.ps1", "version": "' + $version + '", "target": "' + $target + '"}'
        [IO.File]::WriteAllText((Join-Path $dir '.ter-install.json'), $note + "`n")
        Write-Host "Installed ter $version at $exe"
        Write-Host "Wrote $(Join-Path $dir '.ter-install.json'), so ``ter self-update`` updates ter from the releases too."
    } finally {
        Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
    }

    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    $onPath = @($userPath -split ';') + @($env:Path -split ';') | Where-Object { $_ -and ($_.TrimEnd('\') -ieq $dir.TrimEnd('\')) }
    if (-not $onPath) {
        Write-Host ''
        Write-Host "$dir is not on your PATH. Your PATH was not changed."
        Write-Host 'To find ter in new terminals, run this once, then open a new terminal:'
        Write-Host ''
        Write-Host "    [Environment]::SetEnvironmentVariable('Path', '$dir;' + [Environment]::GetEnvironmentVariable('Path', 'User'), 'User')"
        Write-Host ''
        Write-Host "Until then, run it as $exe"
    } else {
        $found = Get-Command ter -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($found -and $found.Source -ine $exe) {
            Write-Host ''
            Write-Host "Your shell finds another ter first: $($found.Source)"
            Write-Host "Remove it (for a ter cargo installed: cargo uninstall ter-cli), or put $dir earlier on your PATH."
        }
    }
    Write-Host ''
    Write-Host 'Next: ter login'
}
