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
  # Windows' own PowerShell does not look at it, and `delias` does.
  if ($env:HTTPS_PROXY) {
    # `user:word@host:8080` is one too.
    $url = $env:HTTPS_PROXY -replace '^(?!\w+://)', 'http://'
    $proxy = New-Object Net.WebProxy $url
    # Nor at the name and the password in it.
    $name, $password = ([Uri]$url).UserInfo -split ':', 2 | ForEach-Object { [Uri]::UnescapeDataString($_) }
    if ($name) { $proxy.Credentials = New-Object Net.NetworkCredential $name, $password }
    [Net.WebRequest]::DefaultWebProxy = $proxy
  }

  $repo = if ($env:DELIAS_REPO) { $env:DELIAS_REPO } else { 'Delias-Labs/Delias' }
  if (-not [Environment]::Is64BitOperatingSystem) {
    throw "no prebuilt binary for 32-bit Windows; build from source: cargo install --git https://github.com/$repo"
  }
  # Windows 11 on ARM runs it too.
  $asset = 'delias-x86_64-pc-windows-msvc.tar.gz'
  $base = if ($env:DELIAS_BASE_URL) { $env:DELIAS_BASE_URL }
    elseif ($env:DELIAS_VERSION -and $env:DELIAS_VERSION -ne 'latest') { "https://github.com/$repo/releases/download/$env:DELIAS_VERSION" }
    else { "https://github.com/$repo/releases/latest/download" }
  $own = Join-Path $env:USERPROFILE '.local\bin'
  # In full, and as Windows spells it: `C:/tools` is a folder too, and PATH is
  # compared by its text.
  $bin = if ($env:DELIAS_BIN_DIR) { $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($env:DELIAS_BIN_DIR) } else { $own }
  $exe = Join-Path $bin 'delias.exe'
  # Literal, here and below: in a plain path PowerShell takes [ ] for a pattern.
  $first = -not (Test-Path -LiteralPath $exe)

  $tmp = Join-Path ([IO.Path]::GetTempPath()) "delias-$([Guid]::NewGuid())"
  [IO.Directory]::CreateDirectory($tmp) | Out-Null
  try {
    Write-Host '- downloading delias'
    Invoke-WebRequest -UseBasicParsing "$base/$asset" -OutFile "$tmp\$asset"
    # Known limit: the checksum comes from the same release as the file, and so
    # does this script, so neither guards against someone who can replace both.
    Invoke-WebRequest -UseBasicParsing "$base/$asset.sha256" -OutFile "$tmp\sha256"
    $want = ([IO.File]::ReadAllText("$tmp\sha256") -split '\s')[0]
    # Not Get-FileHash: an older PowerShell started from a newer one, as npx and
    # `delias update` start it there, does not find that command.
    $file = [IO.File]::OpenRead("$tmp\$asset")
    try { $got = [BitConverter]::ToString([Security.Cryptography.SHA256]::Create().ComputeHash($file)) -replace '-' } finally { $file.Close() }
    if ($want -ne $got) { throw "checksum mismatch: expected $want, got $got" }
    Write-Host '- checksum ok'

    # The one of Windows: Git's takes C: for the name of another machine.
    # And from inside the folder: it reads no path with letters of a language
    # that Windows is not set to, and this one has the user's name in it.
    Push-Location -LiteralPath $tmp
    try { & "$env:SystemRoot\System32\tar.exe" -xzf $asset } finally { Pop-Location }
    if (-not (Test-Path -LiteralPath "$tmp\delias.exe")) { throw "could not unpack $asset" }
    # Windows may refuse to run it, and then the one that works has to stay.
    $version = & "$tmp\delias.exe" --version
    if ($LASTEXITCODE) { throw 'the new delias.exe does not run here' }
    [IO.Directory]::CreateDirectory($bin) | Out-Null

    # As it is written there: a part such as %JAVA_HOME% has to stay one.
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
    $path = $key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
    # What a new terminal gets. The one that runs this may have added more itself.
    $all = "$path;" + [Environment]::GetEnvironmentVariable('Path', 'Machine')
    $there = [Environment]::ExpandEnvironmentVariables($all) -split ';' | ForEach-Object { $_.Replace('/', '\').TrimEnd('\') }
    $known = $there -contains $bin.TrimEnd('\')
    if ($known) {
      # Nothing to do.
    } elseif (-not $first -or $bin -ne $own) {
      # A folder the user chose, or has taken out of PATH since, is theirs to add.
      Write-Host "- $bin is not on your PATH"
    } else {
      $key.SetValue('Path', (@($bin) + @($path -split ';' | Where-Object { $_ }) -join ';'), 'ExpandString')
      # Only this call tells the programs that run, so that a new terminal knows.
      [Environment]::SetEnvironmentVariable('DELIAS_PATH_SET', [NullString]::Value, 'User')
      $known = $true
      Write-Host "- added $bin to your PATH; if this terminal does not find delias, open a new one"
    }
    # And the one that runs this, so that `delias` works in it at once.
    if ($known -and ($env:Path -split ';') -notcontains $bin) { $env:Path = "$bin;$env:Path" }
    $key.Close()

    # The program comes last: where it is, an install has done all the rest.
    # Into its folder first: from another disk it is copied, which can fail.
    [IO.File]::Delete("$exe.new")
    [IO.File]::Move("$tmp\delias.exe", "$exe.new")
    # A program that runs can be renamed and not replaced. What the last
    # install put aside goes now, unless something still runs it.
    Get-ChildItem -LiteralPath $bin -Filter 'delias.exe.*.old' | Remove-Item -ErrorAction SilentlyContinue
    $old = "$exe.$([Guid]::NewGuid()).old"
    if (Test-Path -LiteralPath $exe) { [IO.File]::Move($exe, $old) }
    try { [IO.File]::Move("$exe.new", $exe) } catch {
      if (Test-Path -LiteralPath $old) { [IO.File]::Move($old, $exe) }
      throw
    }
  } finally {
    Remove-Item -Recurse -Force -LiteralPath $tmp -ErrorAction SilentlyContinue
  }
  Write-Host "- installed $version to $bin"

  # Skipped when something else is going to do it.
  if (-not $env:DELIAS_SKIP_INSTALL) {
    & $exe install
    if ($LASTEXITCODE) { throw "delias install failed; run it again: & '$exe' install" }
  }
}
