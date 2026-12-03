<#
.SYNOPSIS
  A private sccache server for one build. Dot-source it:
  `. "$PSScriptRoot\sccache-server.ps1"`.

.DESCRIPTION
  With `build.rustc-wrapper = "sccache"` the rustc that cargo starts is only a
  sccache *client*. The compile itself runs in the sccache server, and the
  client uses the server that already listens on the port (4226, or
  SCCACHE_SERVER_PORT). A server that an earlier build started is not a child
  of this one and is in no job of this one, so a Job Object limit placed on the
  build (win-nice `capc`, `capm`, `capn`, `caps`) covers the clients and
  nothing of what that server compiles: the build escapes the cap.

  A server that nothing was listening for is started by the client from inside
  the build and stays in the build's job. But it also outlives the build, still
  in that job, and the next build, capped or not, uses it.

  Start-OwnSccacheServer therefore does the same in both cases when sccache is
  installed: it starts a server as a child of this process, inside this
  process's job, on a free port, and points everything this process starts at
  it through SCCACHE_SERVER_PORT. It first looks for a server on the port the
  build would have used, and says whether one was there; that server is neither
  used nor stopped. Stop-OwnSccacheServer stops the private server and puts the
  variable back, so nothing is left behind.

  The private server reads the same configuration as any other, so it shares
  the user's cache directory or remote storage and the cache stays warm.
#>

function Get-FreeTcpPort {
    $listener = New-Object System.Net.Sockets.TcpListener([System.Net.IPAddress]::Loopback, 0)
    $listener.Start()
    try {
        return ([System.Net.IPEndPoint]$listener.LocalEndpoint).Port
    } finally {
        $listener.Stop()
    }
}

function Get-SccacheServerPort {
    # The port an sccache client of this process talks to.
    $port = 0
    if ([int]::TryParse($env:SCCACHE_SERVER_PORT, [ref]$port) -and $port -gt 0) {
        return $port
    }
    return 4226
}

function Get-ExistingSccacheServer {
    <#
    .SYNOPSIS
      What listens on the port a build of this process would send its compiles
      to: an object with Port, ProcessId and ProcessName, or $null when
      nothing does. Whatever it is counts, an sccache server or not: a client
      that finds anything there is not going to get a server of its own.
    #>
    [CmdletBinding()]
    param()

    $port = Get-SccacheServerPort
    $listener = Get-NetTCPConnection -State Listen -LocalPort $port -ErrorAction SilentlyContinue |
        Select-Object -First 1
    if (-not $listener) {
        return $null
    }
    $owner = Get-Process -Id $listener.OwningProcess -ErrorAction SilentlyContinue
    return [pscustomobject]@{
        Port        = $port
        ProcessId   = $listener.OwningProcess
        ProcessName = if ($owner) { $owner.ProcessName } else { '?' }
    }
}

function New-SccacheServerProcess {
    # Runs a server on a free port as a child of this process and returns once
    # it listens. Does not touch the environment of this process.
    param(
        [Parameter(Mandatory)][string]$Executable,
        [int]$StartupTimeoutSeconds = 30
    )

    for ($attempt = 1; $attempt -le 3; $attempt++) {
        $port = Get-FreeTcpPort

        $startInfo = New-Object System.Diagnostics.ProcessStartInfo
        $startInfo.FileName = $Executable
        $startInfo.UseShellExecute = $false
        $startInfo.CreateNoWindow = $true
        # Only the server gets these two. SCCACHE_START_SERVER makes the
        # process a server, SCCACHE_NO_DAEMON keeps it in the foreground so
        # that it is our child. They must not reach the build: a client that
        # sees SCCACHE_START_SERVER becomes a server too.
        $startInfo.EnvironmentVariables['SCCACHE_START_SERVER'] = '1'
        $startInfo.EnvironmentVariables['SCCACHE_NO_DAEMON'] = '1'
        $startInfo.EnvironmentVariables['SCCACHE_SERVER_PORT'] = "$port"

        $candidate = [System.Diagnostics.Process]::Start($startInfo)

        # Ready is: this very process listens on the port. Checking the owner,
        # not just that something accepts, is what tells our server from
        # another process that took the port between the probe and the bind.
        $deadline = [DateTime]::UtcNow.AddSeconds($StartupTimeoutSeconds)
        while (-not $candidate.HasExited -and [DateTime]::UtcNow -lt $deadline) {
            $listener = Get-NetTCPConnection -State Listen -LocalPort $port -ErrorAction SilentlyContinue |
                Where-Object { $_.OwningProcess -eq $candidate.Id } |
                Select-Object -First 1
            if ($listener) {
                return [pscustomobject]@{ Process = $candidate; Port = $port }
            }
            Start-Sleep -Milliseconds 100
        }

        if (-not $candidate.HasExited) {
            $candidate.Kill()
            $candidate.WaitForExit()
        }
        $candidate.Dispose()
    }

    throw "Could not start a private sccache server (3 attempts). Not going on: the build would use the server that is already running, which no job limit covers."
}

function Start-OwnSccacheServer {
    <#
    .SYNOPSIS
      Starts a private server and points this process at it. Returns a handle
      for Stop-OwnSccacheServer, or $null when sccache is not on PATH (then
      the build is not using it either). Says on the host what it found and
      did.
    .PARAMETER StartupTimeoutSeconds
      How long to wait for the server to listen, per attempt; three attempts.
      Failing them all throws: carrying on would let the build use the running
      server, outside the job.
    #>
    [CmdletBinding()]
    param([int]$StartupTimeoutSeconds = 30)

    $command = Get-Command sccache -CommandType Application -ErrorAction SilentlyContinue |
        Select-Object -First 1
    if (-not $command) {
        Write-Host '    sccache is not on PATH: no private server started'
        return $null
    }

    $usualPort = Get-SccacheServerPort
    $existing = Get-ExistingSccacheServer

    $started = New-SccacheServerProcess -Executable $command.Source -StartupTimeoutSeconds $StartupTimeoutSeconds

    $previousPort = $env:SCCACHE_SERVER_PORT
    $env:SCCACHE_SERVER_PORT = "$($started.Port)"

    if ($existing) {
        Write-Host ("    sccache: {0} (pid {1}) already listens on port {2}; it is left alone, and the build would have compiled in it, outside any job limit on this script" -f $existing.ProcessName, $existing.ProcessId, $existing.Port)
    } else {
        Write-Host "    sccache: no server is running on port $usualPort"
    }
    Write-Host "    sccache: private server on port $($started.Port) (pid $($started.Process.Id)), in this script's job, stopped when the build ends"

    return [pscustomobject]@{
        Process      = $started.Process
        Port         = $started.Port
        Executable   = $command.Source
        PreviousPort = $previousPort
        Stopped      = $false
    }
}

function Stop-OwnSccacheServer {
    <#
    .SYNOPSIS
      Stops the server Start-OwnSccacheServer started, and restores
      SCCACHE_SERVER_PORT. Takes $null (nothing was started), a server that
      has already exited, and a handle that was already stopped (then it does
      nothing, so it cannot undo what happened after the first stop).
    #>
    [CmdletBinding()]
    param($Server)

    if (-not $Server -or $Server.Stopped) {
        return
    }

    try {
        if (-not $Server.Process.HasExited) {
            # Asks the server on this port, and no other, to finish what it
            # has in flight (the cache writes of the last compiles) and exit.
            $startInfo = New-Object System.Diagnostics.ProcessStartInfo
            $startInfo.FileName = $Server.Executable
            $startInfo.Arguments = '--stop-server'
            $startInfo.UseShellExecute = $false
            $startInfo.CreateNoWindow = $true
            $startInfo.EnvironmentVariables['SCCACHE_SERVER_PORT'] = "$($Server.Port)"
            $stopper = [System.Diagnostics.Process]::Start($startInfo)
            [void]$stopper.WaitForExit(30000)
            $stopper.Dispose()

            if (-not $Server.Process.WaitForExit(15000)) {
                # Our own child, by the handle we got when we started it.
                $Server.Process.Kill()
                $Server.Process.WaitForExit()
            }
        }
    } finally {
        if ($null -eq $Server.PreviousPort) {
            Remove-Item Env:\SCCACHE_SERVER_PORT -ErrorAction SilentlyContinue
        } else {
            $env:SCCACHE_SERVER_PORT = $Server.PreviousPort
        }
        $Server.Process.Dispose()
        $Server.Stopped = $true
    }
}
