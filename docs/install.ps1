# Installs or updates Habitat on Windows:
#
#   irm https://habitat-ai-labs.github.io/habitat/install.ps1 | iex
#
# Puts habitat.exe and the guest it runs in VMs in
# %LOCALAPPDATA%\Programs\habitat, checks them against the release's
# SHA256SUMS, adds that folder to your PATH, then runs `habitat setup`, which
# offers to install QEMU and turn on Windows Hypervisor Platform, and
# downloads the VM image.
#
# Environment:
#   HABITAT_VERSION      a release tag such as v0.1.0 (default: the latest)
#   HABITAT_INSTALL_DIR  where to install (default: %LOCALAPPDATA%\Programs\habitat)
#   HABITAT_NO_SETUP=1   skip `habitat setup`
#   HABITAT_DOWNLOAD_URL where releases are downloaded from (for mirrors)

# Run in a script block so `irm | iex` leaves your session's settings alone.
& {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'
    $repo = 'habitat-ai-labs/habitat'

    if ($env:PROCESSOR_ARCHITECTURE -ne 'AMD64') {
        throw "habitat install: no build for $env:PROCESSOR_ARCHITECTURE yet; build from source: https://github.com/$repo"
    }
    $target = 'x86_64-pc-windows-msvc'
    $archive = "habitat-$target.zip"
    $base = if ($env:HABITAT_DOWNLOAD_URL) { $env:HABITAT_DOWNLOAD_URL } else { "https://github.com/$repo/releases" }
    $url = if ($env:HABITAT_VERSION) { "$base/download/$env:HABITAT_VERSION" } else { "$base/latest/download" }
    $dir = if ($env:HABITAT_INSTALL_DIR) { $env:HABITAT_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'Programs\habitat' }

    $tmp = Join-Path ([IO.Path]::GetTempPath()) ("habitat-" + [Guid]::NewGuid())
    New-Item -ItemType Directory $tmp | Out-Null
    try {
        Write-Host "Downloading $archive..."
        Invoke-WebRequest "$url/$archive" -OutFile "$tmp\$archive" -UseBasicParsing
        Invoke-WebRequest "$url/SHA256SUMS" -OutFile "$tmp\SHA256SUMS" -UseBasicParsing
        $line = Get-Content "$tmp\SHA256SUMS" | Where-Object { $_ -match "\s$([regex]::Escape($archive))$" } | Select-Object -First 1
        if (-not $line) { throw "habitat install: SHA256SUMS has no entry for $archive" }
        $expected = ($line -split '\s+')[0].ToLower()
        $actual = (Get-FileHash "$tmp\$archive" -Algorithm SHA256).Hash.ToLower()
        if ($actual -ne $expected) { throw "habitat install: $archive does not match its checksum; nothing was installed" }

        Expand-Archive "$tmp\$archive" -DestinationPath "$tmp\x" -Force
        New-Item -ItemType Directory -Force $dir | Out-Null
        # A running habitat.exe cannot be overwritten, but it can be renamed.
        $exe = Join-Path $dir 'habitat.exe'
        if (Test-Path $exe) {
            Remove-Item "$exe.old" -Force -ErrorAction SilentlyContinue
            Rename-Item $exe 'habitat.exe.old' -ErrorAction SilentlyContinue
        }
        Copy-Item "$tmp\x\*" $dir -Force
        Remove-Item "$exe.old" -Force -ErrorAction SilentlyContinue
    } finally {
        Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue
    }
    Write-Host "Installed $(& $exe --version) in $dir"

    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    if (-not (($userPath -split ';') -contains $dir)) {
        $newPath = if ($userPath) { "$($userPath.TrimEnd(';'));$dir" } else { $dir }
        [Environment]::SetEnvironmentVariable('Path', $newPath, 'User')
        Write-Host "Added $dir to your PATH (new terminals see it)."
    }
    if (-not (($env:Path -split ';') -contains $dir)) { $env:Path = "$env:Path;$dir" }

    # QEMU, the hypervisor and the VM image: `habitat setup` asks before each step.
    Write-Host ''
    if ($env:HABITAT_NO_SETUP -or $env:HABITAT_NO_QEMU) { & $exe bodies } else { & $exe setup }
    Write-Host ''
    Write-Host 'Next: https://habitat-ai-labs.github.io/habitat/getting-started/quickstart/'
}
