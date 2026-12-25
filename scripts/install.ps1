# Install the Refract server on Windows.
#
#   irm https://raw.githubusercontent.com/sitien173/refract/main/scripts/install.ps1 | iex
#
# Settings, all optional:
#   REFRACT_VERSION         release to install, such as 5.1.0. Default: the latest release.
#   REFRACT_INSTALL_DIR     directory of the binary. Default: ~\.refract\bin.
#   REFRACT_NO_MODIFY_PATH  set to 1 to leave the user PATH unchanged.
#   REFRACT_DOWNLOAD_URL    base URL of the release assets, for a mirror. It needs REFRACT_VERSION.

# "irm | iex" runs in the shell of the user, so this scope keeps the settings below out of it.
& {
    Set-StrictMode -Version 3
    $ErrorActionPreference = 'Stop'
    # The progress bar of Windows PowerShell makes a download many times slower.
    $ProgressPreference = 'SilentlyContinue'
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    $repository = 'sitien173/refract'

    function Get-Asset([string]$Url, [string]$Path) {
        try { Invoke-WebRequest -Uri $Url -OutFile $Path -UseBasicParsing }
        catch { throw "refract install: cannot download ${Url}: $($_.Exception.Message)" }
    }

    # Read and write the raw registry value. [Environment]::GetEnvironmentVariable expands %VARIABLES% in it.
    function Add-UserPath([string]$Directory, [string]$KeyName) {
        $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey($KeyName)
        try {
            $value = [string]$key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
            $entries = @($value -split ';' | Where-Object { $_ })
            if ($entries -contains $Directory) { return $false }
            $key.SetValue('Path', ((@($Directory) + $entries) -join ';'), 'ExpandString')
            return $true
        } finally { $key.Close() }
    }

    if (-not [Environment]::Is64BitOperatingSystem) { throw 'refract install: no release binary for 32-bit Windows' }
    # Windows on Arm runs the x86_64 binary through its emulation.
    $target = 'x86_64-pc-windows-msvc'
    $directory = if ($env:REFRACT_INSTALL_DIR) { $env:REFRACT_INSTALL_DIR } else { Join-Path $HOME '.refract\bin' }
    $temporary = Join-Path ([IO.Path]::GetTempPath()) ('refract-install-' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $temporary | Out-Null
    try {
        $version = "$env:REFRACT_VERSION" -replace '^v', ''
        if (-not $version) {
            if ($env:REFRACT_DOWNLOAD_URL) { throw 'refract install: REFRACT_DOWNLOAD_URL needs REFRACT_VERSION' }
            $release = Join-Path $temporary 'release.json'
            Get-Asset "https://api.github.com/repos/$repository/releases/latest" $release
            $version = (Get-Content -Raw $release | ConvertFrom-Json).tag_name -replace '^v', ''
        }
        if ($version -notmatch '\A[0-9]+\.[0-9]+\.[0-9]+\z') { throw "refract install: invalid version: $version" }

        $asset = "refract-$version-$target.zip"
        $base = if ($env:REFRACT_DOWNLOAD_URL) { $env:REFRACT_DOWNLOAD_URL.TrimEnd('/') } else { "https://github.com/$repository/releases/download/v$version" }
        $archive = Join-Path $temporary $asset
        Write-Host "Downloading $asset"
        Get-Asset "$base/$asset.sha256" "$archive.sha256"
        Get-Asset "$base/$asset" $archive
        $expected = (Get-Content -Raw "$archive.sha256").Trim().Split(' ')[0]
        # Get-FileHash fails in Windows PowerShell when PowerShell 7 starts it, because of an inherited module path.
        $stream = [IO.File]::OpenRead($archive)
        try { $actual = [BitConverter]::ToString([Security.Cryptography.SHA256]::Create().ComputeHash($stream)) -replace '-', '' }
        finally { $stream.Close() }
        if ($actual -ne $expected) { throw "refract install: the SHA-256 of $asset does not match" }

        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $unpacked = Join-Path $temporary 'unpacked'
        [IO.Compression.ZipFile]::ExtractToDirectory($archive, $unpacked)
        $binary = Join-Path $unpacked 'refract.exe'
        $found = [string](& $binary --version)
        if ($LASTEXITCODE -ne 0) { throw 'refract install: the downloaded binary does not run on this system' }
        if (-not $found.Contains($version)) { throw "refract install: the downloaded binary reports $found, not $version" }

        New-Item -ItemType Directory -Path $directory -Force | Out-Null
        $directory = (Resolve-Path -LiteralPath $directory).ProviderPath
        $installed = Join-Path $directory 'refract.exe'
        try { Copy-Item -LiteralPath $binary -Destination $installed -Force }
        catch { throw "refract install: cannot replace ${installed}. Run 'refract stop' if the daemon runs, then try again. $($_.Exception.Message)" }
        Write-Host "Installed refract $version at $installed"
    } finally { Remove-Item -LiteralPath $temporary -Recurse -Force -ErrorAction SilentlyContinue }

    if (($env:Path -split ';') -notcontains $directory) {
        if ($env:REFRACT_NO_MODIFY_PATH -eq '1') {
            Write-Host "Add $directory to your PATH."
        } else {
            if (Add-UserPath $directory 'Environment') {
                # Setting a variable with this API tells running programs, such as Explorer, to read the environment again.
                [Environment]::SetEnvironmentVariable('REFRACT_INSTALL_NOTIFY', $null, 'User')
                Write-Host "Added $directory to the user PATH. Open a new terminal to use it."
            }
            $env:Path = "$directory;$env:Path"
        }
    }
    $current = Get-Command refract -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($current -and $current.Source -ne $installed) { Write-Host "Another refract is first on PATH: $($current.Source)" }
}
