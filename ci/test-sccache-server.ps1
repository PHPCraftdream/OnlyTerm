<#
.SYNOPSIS
  Checks ci\sccache-server.ps1 against the real sccache. Exits 1 on a failed
  check.

.DESCRIPTION
  Starts and stops servers on free ports; compiles nothing, and leaves the
  servers that were already running alone. To see the point of the script, run
  it inside a job limit:

      capc 10 powershell -NoProfile -File ci\test-sccache-server.ps1

  Without a job the check "the private server is in this process's job" is
  skipped, because there is no job to be in.
#>
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'sccache-server.ps1')

Add-Type -Namespace SccacheTest -Name Native -MemberDefinition '[System.Runtime.InteropServices.DllImport("kernel32.dll", SetLastError = true)] public static extern bool IsProcessInJob(System.IntPtr process, System.IntPtr job, out bool result);'

$failures = New-Object System.Collections.Generic.List[string]

function Assert-That {
    param([bool]$Condition, [string]$Message)
    if ($Condition) {
        Write-Host "ok    $Message"
    } else {
        Write-Host "FAIL  $Message" -ForegroundColor Red
        $failures.Add($Message)
    }
}

function Test-InAnyJob {
    param([System.Diagnostics.Process]$Process)
    $result = $false
    if (-not [SccacheTest.Native]::IsProcessInJob($Process.Handle, [System.IntPtr]::Zero, [ref]$result)) {
        throw "IsProcessInJob failed for pid $($Process.Id)"
    }
    return $result
}

function Test-Listening {
    param([int]$Port)
    return [bool](Get-NetTCPConnection -State Listen -LocalPort $Port -ErrorAction SilentlyContinue)
}

function Get-SccachePids {
    return @(Get-Process sccache -ErrorAction SilentlyContinue | ForEach-Object { $_.Id })
}

function Set-ServerPort {
    param($Port)
    if ($null -eq $Port) {
        Remove-Item Env:\SCCACHE_SERVER_PORT -ErrorAction SilentlyContinue
    } else {
        $env:SCCACHE_SERVER_PORT = "$Port"
    }
}

$self = [System.Diagnostics.Process]::GetCurrentProcess()
$savedPath = $env:PATH
$savedPort = $env:SCCACHE_SERVER_PORT
$sccache = Get-Command sccache -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1

try {
    # --- sccache is not installed: nothing starts, nothing changes ---------
    $env:PATH = $env:SystemRoot
    try {
        $none = Start-OwnSccacheServer 6>$null
    } finally {
        $env:PATH = $savedPath
    }
    Assert-That ($null -eq $none) 'without sccache on PATH nothing is started'
    Stop-OwnSccacheServer $none
    Assert-That ($env:SCCACHE_SERVER_PORT -eq $savedPort) 'stopping nothing leaves SCCACHE_SERVER_PORT alone'

    if (-not $sccache) {
        Write-Host 'skip  sccache is not installed here: only the missing-sccache case could be checked'
    } else {
        $pidsBefore = Get-SccachePids

        # --- no server runs on the build's port: a private one is started too
        # Otherwise the server the build starts would outlive it, in its job.
        $idle = Get-FreeTcpPort
        Set-ServerPort $idle
        Assert-That ($null -eq (Get-ExistingSccacheServer)) 'a port nothing listens on has no existing server'
        $alone = Start-OwnSccacheServer 6>$null
        Assert-That ($null -ne $alone) 'with no server running, a private one is started all the same'
        Assert-That ($alone.Port -ne $idle -and $env:SCCACHE_SERVER_PORT -eq "$($alone.Port)") 'and the build is pointed at it'
        Assert-That ($alone.PreviousPort -eq "$idle") 'the port it replaced is remembered'
        $alonePid = $alone.Process.Id
        Stop-OwnSccacheServer $alone
        Assert-That ($null -eq (Get-Process -Id $alonePid -ErrorAction SilentlyContinue)) 'it is gone when the build ends, nothing is left behind'
        Assert-That ($env:SCCACHE_SERVER_PORT -eq "$idle") 'and the earlier port is back'

        # --- a server is already running: a private one is started next to it
        # The stand-in is a server this script started, so it can be stopped
        # without touching anybody's real one.
        $standIn = New-SccacheServerProcess -Executable $sccache.Source
        $standInPid = $standIn.Process.Id
        $first = $null
        $second = $null
        try {
            Set-ServerPort $standIn.Port
            $found = Get-ExistingSccacheServer
            Assert-That ($null -ne $found -and $found.ProcessId -eq $standInPid -and $found.Port -eq $standIn.Port) 'a running server is found, with its pid and port'
            Assert-That ($found.ProcessName -eq 'sccache') 'and named'

            $first = Start-OwnSccacheServer 6>$null
            Assert-That ($null -ne $first) 'with a server running, a private one is started'
            $firstPid = $first.Process.Id
            $firstPort = $first.Port
            Assert-That ($firstPid -ne $standInPid -and $firstPort -ne $standIn.Port) 'it is a different process on a different port'
            Assert-That ($firstPort -ne 4226) 'it does not take the default port'
            Assert-That (Test-Listening $firstPort) 'it listens on its port'
            Assert-That ($env:SCCACHE_SERVER_PORT -eq "$firstPort") 'this process now points at it through SCCACHE_SERVER_PORT'
            Assert-That ($first.PreviousPort -eq "$($standIn.Port)") 'the port it replaced is remembered'
            Assert-That ($null -eq $env:SCCACHE_START_SERVER -and $null -eq $env:SCCACHE_NO_DAEMON) 'the server-only variables did not leak into this process'

            $parent = (Get-CimInstance Win32_Process -Filter "ProcessId = $firstPid").ParentProcessId
            Assert-That ($parent -eq $self.Id) 'it is a child of this process, not a detached daemon'

            if (Test-InAnyJob $self) {
                Assert-That (Test-InAnyJob $first.Process) 'it is inside the job this process is in, so the job limits cover it'
            } else {
                Write-Host 'skip  this process is not in a job: run the script under capc to check the private server is in it'
            }

            # A second build at the same time must not share the first one's server.
            $second = Start-OwnSccacheServer 6>$null
            Assert-That ($null -ne $second -and $second.Port -ne $firstPort) 'a second private server gets a port of its own'
            Assert-That ($second.PreviousPort -eq "$firstPort") 'and remembers the first one''s port'
            Stop-OwnSccacheServer $second
            $second = $null
            Assert-That ($env:SCCACHE_SERVER_PORT -eq "$firstPort") 'stopping the second puts back the first one''s port'
            Assert-That ($null -ne (Get-Process -Id $firstPid -ErrorAction SilentlyContinue)) 'the first private server is not touched by that'
        } finally {
            if ($second) { Stop-OwnSccacheServer $second }
            if ($first) { Stop-OwnSccacheServer $first }
        }

        Assert-That ($null -eq (Get-Process -Id $firstPid -ErrorAction SilentlyContinue)) 'stopping ends the private server'
        Assert-That (-not (Test-Listening $firstPort)) 'its port is free again'
        Assert-That ($env:SCCACHE_SERVER_PORT -eq "$($standIn.Port)") 'the port of the server that was running is back'
        Assert-That ($null -ne (Get-Process -Id $standInPid -ErrorAction SilentlyContinue) -and (Test-Listening $standIn.Port)) 'the server that was already running is left alone'

        Stop-OwnSccacheServer $first
        Assert-That ($env:SCCACHE_SERVER_PORT -eq "$($standIn.Port)") 'stopping a second time changes nothing'

        # --- anything that listens on the port counts ----------------------
        $squatter = New-Object System.Net.Sockets.TcpListener([System.Net.IPAddress]::Loopback, 0)
        $squatter.Start()
        try {
            Set-ServerPort ([System.Net.IPEndPoint]$squatter.LocalEndpoint).Port
            $other = Get-ExistingSccacheServer
            Assert-That ($null -ne $other -and $other.ProcessId -eq $self.Id) 'a process that is not sccache on the port is found as well'
            $third = Start-OwnSccacheServer 6>$null
            Assert-That ($null -ne $third) 'and a private server is started next to it'
            Stop-OwnSccacheServer $third
        } finally {
            $squatter.Stop()
        }

        # --- no variable: the default port is the one that is looked at ----
        Set-ServerPort $null
        Assert-That ((Get-SccacheServerPort) -eq 4226) 'with no SCCACHE_SERVER_PORT the usual port is 4226'
        $defaultSeen = Get-ExistingSccacheServer
        Assert-That ((Test-Listening 4226) -eq ($null -ne $defaultSeen)) 'and a server on it is found exactly when something listens there'
        $viaDefault = Start-OwnSccacheServer 6>$null
        Assert-That ($null -ne $viaDefault -and $viaDefault.Port -ne 4226) 'a private server is started, never on 4226'
        Assert-That ($null -eq $viaDefault.PreviousPort) 'there was no variable to remember'
        Stop-OwnSccacheServer $viaDefault
        Assert-That ($null -eq $env:SCCACHE_SERVER_PORT) 'with no variable before, there is none after'

        # --- clean up the stand-in, then check nobody else was hurt --------
        Stop-OwnSccacheServer ([pscustomobject]@{
                Process = $standIn.Process; Port = $standIn.Port; Executable = $sccache.Source
                PreviousPort = $null; Stopped = $false
            })
        Assert-That ($null -eq (Get-Process -Id $standInPid -ErrorAction SilentlyContinue)) 'the stand-in server is gone'

        $lost = @($pidsBefore | Where-Object { (Get-SccachePids) -notcontains $_ })
        Assert-That ($lost.Count -eq 0) 'servers that were running before the script are still running'
    }
} finally {
    $env:PATH = $savedPath
    Set-ServerPort $savedPort
}

if ($failures.Count -gt 0) {
    Write-Host "`n$($failures.Count) check(s) failed." -ForegroundColor Red
    exit 1
}
Write-Host "`nAll checks passed."
