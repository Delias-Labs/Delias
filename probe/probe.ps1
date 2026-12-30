# Which one spelling of a command every shell of an agent runs, and what a shell costs.
$ErrorActionPreference = 'Continue'
rustc -O argv.rs -o argv.exe
$plain = Join-Path $env:RUNNER_TEMP 'jane'
$spaced = Join-Path $env:RUNNER_TEMP 'Jane Doe'
foreach ($h in $plain, $spaced) {
  New-Item -ItemType Directory -Force (Join-Path $h '.local\bin') | Out-Null
  Copy-Item argv.exe (Join-Path $h '.local\bin\delias.exe')
}
$gitbash = 'C:\Program Files\Git\bin\bash.exe'
$shells = @(
  @('gitbash', $gitbash, @('-c')),
  @('powershell', 'powershell.exe', @('-NoProfile', '-Command')),
  @('pwsh', 'pwsh.exe', @('-NoProfile', '-Command')),
  @('cmd', 'cmd.exe', @('/d', '/s', '/c'))
)
function Run($exe, $arguments, $homeDir) {
  $i = [Diagnostics.ProcessStartInfo]::new($exe)
  foreach ($a in $arguments) { $i.ArgumentList.Add($a) }
  $i.RedirectStandardInput = $true; $i.RedirectStandardOutput = $true; $i.RedirectStandardError = $true
  $i.StandardInputEncoding = [Text.UTF8Encoding]::new($false); $i.StandardOutputEncoding = [Text.Encoding]::UTF8
  $i.Environment['USERPROFILE'] = $homeDir
  $i.Environment['HOMEDRIVE'] = $homeDir.Substring(0, 2); $i.Environment['HOMEPATH'] = $homeDir.Substring(2)
  $null = $i.Environment.Remove('HOME')
  $t = [Diagnostics.Stopwatch]::StartNew()
  $p = [Diagnostics.Process]::Start($i)
  $p.StandardInput.Write('{"prompt":"größe 日本"}'); $p.StandardInput.Close()
  $out = $p.StandardOutput.ReadToEnd().Trim(); $err = $p.StandardError.ReadToEnd().Trim(); $p.WaitForExit()
  [pscustomobject]@{ ms = $t.ElapsedMilliseconds; code = $p.ExitCode; out = $out; err = ($err -split "`n")[0] }
}
foreach ($h in $plain, $spaced) {
  $back = Join-Path $h '.local\bin\delias.exe'; $fwd = $back.Replace('\', '/')
  $forms = [ordered]@{
    'tilde'      = '~/.local/bin/delias.exe hook prompt'
    'tilde-back' = '~\.local\bin\delias.exe hook prompt'
    'forward'    = "$fwd hook prompt"
    'back'       = "$back hook prompt"
    'dquoted'    = "`"$fwd`" hook prompt"
    'call'       = "& '$back' hook prompt"
  }
  foreach ($f in $forms.Keys) { foreach ($s in $shells) {
    $r = Run $s[1] ($s[2] + $forms[$f]) $h
    $ok = $r.out -eq 'args=["hook", "prompt"] stdin="{\"prompt\":\"größe 日本\"}"'
    "{0,-9} {1,-11} {2,-11} ok={3,-5} code={4} {5} | {6}" -f (Split-Path $h -Leaf), $f, $s[0], $ok, $r.code, $(if ($ok) { '' } else { $r.out }), $(if ($ok) { '' } else { $r.err })
  } }
}
'--- milliseconds of one start, 15 tries, sorted'
$back = Join-Path $plain '.local\bin\delias.exe'
$rows = [ordered]@{ 'no shell' = @($back, @('hook', 'prompt')) }
foreach ($s in $shells) { $rows[$s[0]] = @($s[1], ($s[2] + '~/.local/bin/delias.exe hook prompt')) }
foreach ($k in $rows.Keys) { "{0,-11} {1}" -f $k, ((1..15 | ForEach-Object { (Run $rows[$k][0] $rows[$k][1] $plain).ms } | Sort-Object) -join ' ') }
