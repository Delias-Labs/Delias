# Delias installer for Windows.
#
#   irm https://raw.githubusercontent.com/Delias-Labs/Delias/main/install.ps1 | iex
#
# Fetches one program, puts its folder on the user's PATH and runs `delias
# install`. The same steps, and the same settings, as install.sh.
& {
  $ErrorActionPreference = 'Stop'
  # Windows PowerShell spends most of a download on drawing its progress.
  $ProgressPreference = 'SilentlyContinue'
  # An old one asks for less than GitHub accepts.
  [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor 3072

  $repo = if ($env:DELIAS_REPO) { $env:DELIAS_REPO } else { 'Delias-Labs/Delias' }
  if (-not [Environment]::Is64BitOperatingSystem) {
    throw "no prebuilt binary for 32-bit Windows; build from source: cargo install --git https://github.com/$repo"
  }
  # Windows on ARM runs it too.
  $asset = 'delias-x86_64-pc-windows-msvc.tar.gz'
  $base = if ($env:DELIAS_BASE_URL) { $env:DELIAS_BASE_URL }
    elseif ($env:DELIAS_VERSION -and $env:DELIAS_VERSION -ne 'latest') { "https://github.com/$repo/releases/download/$env:DELIAS_VERSION" }
    else { "https://github.com/$repo/releases/latest/download" }
  $own = Join-Path $env:USERPROFILE '.local\bin'
  $bin = if ($env:DELIAS_BIN_DIR) { $env:DELIAS_BIN_DIR } else { $own }
  $exe = Join-Path $bin 'delias.exe'
  $first = -not (Test-Path $exe)

  $tmp = Join-Path ([IO.Path]::GetTempPath()) "delias-$([Guid]::NewGuid())"
  New-Item -ItemType Directory $tmp | Out-Null
  try {
    Write-Host '- downloading delias'
    Invoke-WebRequest -UseBasicParsing "$base/$asset" -OutFile "$tmp\$asset"
    # Known limit: the checksum comes from the same release as the file, and so
    # does this script, so neither guards against someone who can replace both.
    Invoke-WebRequest -UseBasicParsing "$base/$asset.sha256" -OutFile "$tmp\sha256"
    $want = ((Get-Content "$tmp\sha256" -Raw) -split '\s')[0]
    # Not Get-FileHash: an older PowerShell started from a newer one, as npx and
    # `delias update` start it there, does not find that command.
    $file = [IO.File]::OpenRead("$tmp\$asset")
    try { $got = [BitConverter]::ToString([Security.Cryptography.SHA256]::Create().ComputeHash($file)) -replace '-' } finally { $file.Close() }
    if ($want -ne $got) { throw "checksum mismatch: expected $want, got $got" }
    Write-Host '- checksum ok'

    # The one of Windows: Git's takes C: for the name of another machine.
    & "$env:SystemRoot\System32\tar.exe" -xzf "$tmp\$asset" -C $tmp
    if (-not (Test-Path "$tmp\delias.exe")) { throw "could not unpack $asset" }
    # Windows may refuse to run it, and then the one that works has to stay.
    $version = & "$tmp\delias.exe" --version
    if ($LASTEXITCODE) { throw 'the new delias.exe does not run here' }
    New-Item -ItemType Directory -Force $bin | Out-Null

    # As it is written there: a part such as %JAVA_HOME% has to stay one.
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
    $path = $key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
    # What a new terminal gets. The one that runs this may have added more itself.
    $all = "$path;" + [Environment]::GetEnvironmentVariable('Path', 'Machine')
    $there = [Environment]::ExpandEnvironmentVariables($all) -split ';' | ForEach-Object { $_.TrimEnd('\') }
    if ($there -contains $bin.TrimEnd('\')) {
      # Nothing to do.
    } elseif (-not $first -or $bin -ne $own) {
      # A folder the user chose, or has taken out of PATH since, is theirs to add.
      Write-Host "- $bin is not on your PATH"
    } else {
      $key.SetValue('Path', (@($bin) + @($path -split ';' | Where-Object { $_ }) -join ';'), 'ExpandString')
      # Only this call tells the programs that run, so that a new terminal knows.
      [Environment]::SetEnvironmentVariable('DELIAS_PATH_SET', $null, 'User')
      Write-Host "- added $bin to your PATH; terminals open now do not know it yet"
    }
    $key.Close()

    # The program comes last: where it is, an install has done all the rest.
    # Into its folder first: from another disk it is copied, which can fail.
    Move-Item -Force "$tmp\delias.exe" "$exe.new"
    # A program that runs can be renamed and not replaced. What the last
    # install put aside goes now, unless something still runs it.
    Remove-Item "$exe.*.old" -ErrorAction SilentlyContinue
    $old = "$exe.$([Guid]::NewGuid()).old"
    if (Test-Path $exe) { Move-Item $exe $old }
    try { Move-Item "$exe.new" $exe } catch {
      if (Test-Path $old) { Move-Item $old $exe }
      throw
    }
  } finally {
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
  }
  Write-Host "- installed $version to $bin"

  # Skipped when something else is going to do it.
  if (-not $env:DELIAS_SKIP_INSTALL) {
    & $exe install
    if ($LASTEXITCODE) { throw "delias install failed; run it again: & '$exe' install" }
  }
}
