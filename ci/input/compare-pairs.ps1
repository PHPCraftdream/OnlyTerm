<#
.SYNOPSIS
  Runs the paste stand on two conpty.dll / OpenConsole.exe pairs and prints
  the cases side by side, so that an update of the pair can be judged before
  the files in assets/windows/conhost are replaced.

.DESCRIPTION
  The same copy of onlyterm-input-probe.exe is placed in a new folder with
  each pair (the stand loads the pair that lies beside it, so the folder is
  the pair under test). Nothing is installed and no OnlyTerm process is
  touched. Build the stand first: cargo build -p onlyterm-input-probe.

.EXAMPLE
  ci/input/compare-pairs.ps1 -OldPair C:\old -NewPair assets\windows\conhost

  Exit code: 0 when the new pair passes every case, 1 when it fails one, 2 when
  a case never reached its mode (it proves nothing), 3 on a usage error.
#>
param(
    [Parameter(Mandatory)] [string] $OldPair,
    [Parameter(Mandatory)] [string] $NewPair,
    [string] $Probe = 'target\debug\onlyterm-input-probe.exe'
)

$ErrorActionPreference = 'Stop'
$pairFiles = 'conpty.dll', 'OpenConsole.exe'

function Invoke-Stand([string] $Pair, [string] $Name) {
    foreach ($f in $pairFiles) {
        if (-not (Test-Path -LiteralPath (Join-Path $Pair $f))) { throw "$Pair has no $f" }
    }
    $dir = Join-Path ([IO.Path]::GetTempPath()) ("onlyterm-pair-$Name-" + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $dir | Out-Null
    Copy-Item -LiteralPath $Probe -Destination (Join-Path $dir 'onlyterm-input-probe.exe')
    foreach ($f in $pairFiles) { Copy-Item -LiteralPath (Join-Path $Pair $f) -Destination $dir }
    $report = Join-Path $dir 'report.json'
    $p = Start-Process -FilePath (Join-Path $dir 'onlyterm-input-probe.exe') `
        -ArgumentList 'drive', '--out', $report -WorkingDirectory $dir -NoNewWindow -PassThru
    if (-not $p.WaitForExit(300000)) {
        # The stand started just above; nothing else.
        $p.Kill()
        throw "the stand did not finish for $Name"
    }
    $json = Get-Content -Raw -LiteralPath $report | ConvertFrom-Json
    Remove-Item -Recurse -Force -LiteralPath $dir
    return $json
}

if (-not (Test-Path -LiteralPath $Probe)) { Write-Error "no stand at $Probe"; exit 3 }
$old = Invoke-Stand $OldPair 'old'
$new = Invoke-Stand $NewPair 'new'

foreach ($side in @(@('old', $old), @('new', $new))) {
    $r = $side[1]
    '{0}: conpty {1}  host {2}  beside={3}  pass={4} fail={5} blocked={6}' -f $side[0],
        $r.host.conpty_sha256.Substring(0, 12), $r.host.open_console_sha256.Substring(0, 12),
        $r.host.conpty_loaded_beside_driver, $r.passed, $r.failed, $r.blocked
}
''
'{0,-34} {1,-8} {2,-8}' -f 'case', 'old', 'new'
for ($i = 0; $i -lt $new.cases.Count; $i++) {
    '{0,-34} {1,-8} {2,-8}' -f $new.cases[$i].case, $old.cases[$i].status, $new.cases[$i].status
}

if ($new.failed -gt 0) { exit 1 }
if ($new.blocked -gt 0) { exit 2 }
exit 0
