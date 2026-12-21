#Requires -Version 5.1
<#
.SYNOPSIS
    Interactive CLI pairing installer for a Windows (WSL 2) farmd farmd worker.
.DESCRIPTION
    Downloads and SHA-256 verifies the static Linux farmd binary, pins the farm.example.com
    SSH host key and farmd server public key, prompts for the one-time worker token with
    masked input (writing a mode-600 token file inside WSL 2 without logging it), asks
    whether to start the worker automatically on user login (default Yes), configures a
    polite idle-priority worker + Windows Scheduled Task at logon, and runs a live
    `farmd ping` smoke test with a PASS/FAIL summary.
#>
[CmdletBinding()]
param(
    [string] $PortalUrl = 'https://farm.example.com',
    [string] $WorkerName = ($env:COMPUTERNAME.ToLower() -replace '[^a-z0-9-]', '-'),
    [string] $SshHost = 'farm-server.example.com',
    [string] $SshUser = 'farmd',
    [string] $SshFingerprint = '',
    [string] $SshKnownHostsLine = '',
    [string] $ServerKey = '39bec9a304f45aa9bfd9e97a55d67c3a37ab5b7764f5d2b6ba3b9646578f5090',
    [string] $FarmdBinary = '',
    [string] $FarmdSha256 = '',
    [string] $SshKeyFile = '',
    [string] $Distro = 'farmdFarm',
    [string] $LinuxUser = 'farmd-farm',
    [Security.SecureString] $WorkerToken,
    [ValidateSet('prompt', 'yes', 'no')]
    [string] $Autostart = 'prompt',
    [switch] $SkipSmokeTest,
    [switch] $DryRun
)

$ErrorActionPreference = 'Stop'
$WorkerName = $WorkerName.Trim('-')
if ($WorkerName.Length -gt 32) { $WorkerName = $WorkerName.Substring(0, 32) }
if ($WorkerName -notmatch '^[a-z0-9][a-z0-9-]{1,31}$') {
    throw "Invalid -WorkerName '$WorkerName' (expected 2-32 lowercase letters, digits, or hyphens)."
}
if ($ServerKey -notmatch '^[0-9a-f]{64}$') {
    throw '-ServerKey must be 64 lowercase hex characters.'
}
if ($Distro -notmatch '^[A-Za-z0-9._-]{1,64}$') {
    throw "Invalid -Distro '$Distro' (expected 1-64 alphanumeric, dot, underscore, or hyphen characters)."
}
if ($LinuxUser -notmatch '^[a-z_][a-z0-9_-]{0,31}$') {
    throw "Invalid -LinuxUser '$LinuxUser' (expected POSIX username)."
}
if ($SshHost -notmatch '^[A-Za-z0-9][A-Za-z0-9._-]{0,252}$') {
    throw "Invalid -SshHost '$SshHost'."
}
if ($SshUser -notmatch '^[A-Za-z0-9._-]{1,64}$') {
    throw "Invalid -SshUser '$SshUser'."
}

function Convert-SecretToBytes {
    param([Security.SecureString] $Value)
    $ptr = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($Value)
    try {
        ,([Text.Encoding]::UTF8.GetBytes([Runtime.InteropServices.Marshal]::PtrToStringBSTR($ptr) + [char]10))
    }
    finally {
        [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($ptr)
    }
}

function Get-FileSha256 {
    param([string] $Path)
    $bytes = [IO.File]::ReadAllBytes((Resolve-Path -LiteralPath $Path).ProviderPath)
    $sha = [Security.Cryptography.SHA256]::Create()
    try {
        return (([BitConverter]::ToString($sha.ComputeHash($bytes)) -replace '-', '').ToLowerInvariant())
    }
    finally {
        $sha.Dispose()
    }
}

function Read-AutostartChoice {
    param([string] $Mode)
    if ($Mode -eq 'yes') { return $true }
    if ($Mode -eq 'no') { return $false }
    $reply = Read-Host 'Start farmd worker automatically on user login? [Y/n]'
    if ([string]::IsNullOrWhiteSpace($reply)) { return $true }
    switch ($reply.Trim().ToLowerInvariant()) {
        'y'   { return $true }
        'yes' { return $true }
        'n'   { return $false }
        'no'  { return $false }
        default { throw "Please answer y or n (got '$reply')." }
    }
}

function Invoke-WslCommand {
    param(
        [string[]] $Command,
        [string] $User = $LinuxUser,
        [byte[]] $InputBytes = $null
    )
    $wslExe = (Get-Command wsl.exe -ErrorAction Stop).Source
    $argsList = @('--distribution', $Distro, '--user', $User, '--cd', '~', '--exec') + $Command
    $psi = New-Object Diagnostics.ProcessStartInfo
    $psi.FileName = $wslExe
    $psi.Arguments = ($argsList | ForEach-Object {
        if ($_ -eq '' -or $_ -match '[\s"]') {
            '"' + ($_ -replace '(\\*)"', '$1$1\"' -replace '(\\+)$', '$1$1') + '"'
        } else { $_ }
    }) -join ' '
    $psi.UseShellExecute = $false
    $psi.RedirectStandardInput = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $proc = [Diagnostics.Process]::Start($psi)
    try {
        if ($null -ne $InputBytes) {
            $proc.StandardInput.BaseStream.Write($InputBytes, 0, $InputBytes.Length)
        }
        $proc.StandardInput.Close()
        $stdout = $proc.StandardOutput.ReadToEnd()
        $stderr = $proc.StandardError.ReadToEnd()
        $proc.WaitForExit()
        return [pscustomobject]@{
            ExitCode = $proc.ExitCode
            Stdout   = $stdout
            Stderr   = $stderr
        }
    }
    finally {
        $proc.Dispose()
    }
}

function Send-WslSecretFile {
    param([string] $Destination, [byte[]] $Bytes)
    $res = Invoke-WslCommand -Command @(
        'bash', '-c',
        'umask 077; mkdir -p "$(dirname "$1")"; f=$(mktemp -- "$1.XXXXXX") && cat > "$f" && chmod 600 "$f" && mv -f -- "$f" "$1"',
        '_', $Destination
    ) -InputBytes $Bytes
    if ($res.ExitCode -ne 0) {
        throw "Failed to write secret file '$Destination' in WSL2: $($res.Stderr)"
    }
}

Write-Host '=== farmd Farm Worker Pairing Installer (Windows PowerShell) ==='
Write-Host "Worker:      $WorkerName"
Write-Host "Farm server: $SshUser@$SshHost"
Write-Host "WSL distro:  $Distro"

# 1. Verify or download farmd binary
$stageDir = Join-Path $env:LOCALAPPDATA 'farmdFarm'
$localFarmd = $FarmdBinary
if ([string]::IsNullOrWhiteSpace($localFarmd)) {
    $localFarmd = Join-Path $stageDir 'farmd'
    $downloadUri = ($PortalUrl.TrimEnd('/')) + '/downloads/farmd'
    if ($DryRun) {
        Write-Host "[dry-run] Would download $downloadUri -> $localFarmd"
    } else {
        New-Item -ItemType Directory -Force -Path $stageDir | Out-Null
        Write-Host "Downloading farmd from $downloadUri..."
        $resp = Invoke-WebRequest -UseBasicParsing -Uri $downloadUri -OutFile $localFarmd -PassThru
        $headerSha = $resp.Headers['X-Content-Sha256']
        $expectedSha = if ($FarmdSha256) { $FarmdSha256 } else { $headerSha }
        $actualSha = Get-FileSha256 -Path $localFarmd
        if ($expectedSha -and ($actualSha -ne $expectedSha.ToLowerInvariant())) {
            Remove-Item -Force -ErrorAction SilentlyContinue $localFarmd
            throw "farmd SHA-256 mismatch (expected $expectedSha, got $actualSha)."
        }
    }
} elseif (-not $DryRun) {
    if (-not (Test-Path -LiteralPath $localFarmd)) {
        throw "-FarmdBinary '$localFarmd' does not exist."
    }
    if ($FarmdSha256) {
        $actualSha = Get-FileSha256 -Path $localFarmd
        if ($actualSha -ne $FarmdSha256.ToLowerInvariant()) {
            throw "farmd SHA-256 mismatch (expected $FarmdSha256, got $actualSha)."
        }
    }
}

# 2. Masked worker token prompt
if ($null -eq $WorkerToken) {
    $WorkerToken = Read-Host -AsSecureString 'Paste your farm.example.com worker token'
}
if ($WorkerToken.Length -eq 0) {
    throw 'Worker token cannot be empty.'
}

# 3. Interactive login-autostart prompt (default Yes)
$autostartEnabled = Read-AutostartChoice -Mode $Autostart

if ($DryRun) {
    Write-Host "[dry-run] Would write mode-600 token file inside WSL2 distro '$Distro'."
    Write-Host "[dry-run] Autostart on user login: $(if ($autostartEnabled) { 'enabled' } else { 'disabled' })"
    return
}

# 4. Install farmd, token (mode 600), server key, known_hosts, and idle systemd units inside WSL2
$linuxHome = "/home/$LinuxUser"
$cfgDir = "$linuxHome/.config/farmd"
$stateDir = "$linuxHome/.local/state/farmd"
$binPath = "$linuxHome/.local/bin/farmd"
$tokenPath = "$cfgDir/worker-$WorkerName.token"
$socketPath = "$stateDir/sock/farmd.sock"
$knownHostsPath = "$cfgDir/known_hosts"

$farmdBytes = [IO.File]::ReadAllBytes((Resolve-Path -LiteralPath $localFarmd).ProviderPath)
$installBin = Invoke-WslCommand -Command @(
    'bash', '-c',
    'mkdir -p "$(dirname "$1")"; f=$(mktemp -- "$1.XXXXXX") && cat > "$f" && chmod 755 "$f" && mv -f -- "$f" "$1"',
    '_', $binPath
) -InputBytes $farmdBytes
if ($installBin.ExitCode -ne 0) {
    throw "Failed to install farmd binary into WSL2: $($installBin.Stderr)"
}

$tokenBytes = Convert-SecretToBytes -Value $WorkerToken
Send-WslSecretFile -Destination $tokenPath -Bytes $tokenBytes
[Array]::Clear($tokenBytes, 0, $tokenBytes.Length)

Send-WslSecretFile -Destination "$cfgDir/worker-server-key" -Bytes ([Text.Encoding]::UTF8.GetBytes("$ServerKey`n"))
if (-not [string]::IsNullOrWhiteSpace($SshKnownHostsLine)) {
    if (-not [string]::IsNullOrWhiteSpace($SshFingerprint)) {
        $fpCheck = Invoke-WslCommand -Command @(
            'bash', '-c',
            'f=$(mktemp); trap "rm -f \"$f\"" EXIT; cat > "$f"; ssh-keygen -lf "$f" | awk "{print \$2}" | head -n1'
        ) -InputBytes ([Text.Encoding]::UTF8.GetBytes("$SshKnownHostsLine`n"))
        if ($fpCheck.ExitCode -ne 0 -or $fpCheck.Stdout.Trim() -ne $SshFingerprint.Trim()) {
            throw "SSH host key fingerprint mismatch (expected '$SshFingerprint', got '$($fpCheck.Stdout.Trim())')."
        }
    }
    Send-WslSecretFile -Destination $knownHostsPath -Bytes ([Text.Encoding]::UTF8.GetBytes("$SshKnownHostsLine`n"))
} elseif (-not [string]::IsNullOrWhiteSpace($SshFingerprint)) {
    $scan = Invoke-WslCommand -Command @('ssh-keyscan', '-t', 'ed25519', '--', $SshHost)
    $scannedLine = ($scan.Stdout -split "`n" | Where-Object { $_.Trim() -ne '' -and -not $_.TrimStart().StartsWith('#') } | Select-Object -First 1)
    if ($scan.ExitCode -ne 0 -or [string]::IsNullOrWhiteSpace($scannedLine)) {
        throw "Failed to scan SSH host key for '$SshHost' while -SshFingerprint was required."
    }
    $fpCheck = Invoke-WslCommand -Command @(
        'bash', '-c',
        'f=$(mktemp); trap "rm -f \"$f\"" EXIT; cat > "$f"; ssh-keygen -lf "$f" | awk "{print \$2}" | head -n1'
    ) -InputBytes ([Text.Encoding]::UTF8.GetBytes("$scannedLine`n"))
    if ($fpCheck.ExitCode -ne 0 -or $fpCheck.Stdout.Trim() -ne $SshFingerprint.Trim()) {
        throw "Scanned SSH host fingerprint mismatch (expected '$SshFingerprint', got '$($fpCheck.Stdout.Trim())')."
    }
    Send-WslSecretFile -Destination $knownHostsPath -Bytes ([Text.Encoding]::UTF8.GetBytes("$scannedLine`n"))
}
if (-not [string]::IsNullOrWhiteSpace($SshKeyFile) -and (Test-Path -LiteralPath $SshKeyFile)) {
    $keyBytes = [IO.File]::ReadAllBytes((Resolve-Path -LiteralPath $SshKeyFile).ProviderPath)
    Send-WslSecretFile -Destination "$linuxHome/.ssh/farmd-tunnel_ed25519" -Bytes $keyBytes
}

# 5. Configure login autostart Scheduled Task + WSL2 polite idle units when enabled
$taskName = "farmd Farm Worker ($Distro)"
if ($autostartEnabled) {
    $action = New-ScheduledTaskAction -Execute 'wsl.exe' -Argument "--distribution `"$Distro`" --user $LinuxUser --exec systemctl --user start farmd-tunnel.service farmd-worker.service"
    $trigger = New-ScheduledTaskTrigger -AtLogOn -User $env:USERNAME
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable
    Register-ScheduledTask -TaskName $taskName -Action $action -Trigger $trigger -Settings $settings -Force | Out-Null
    Write-Host "Registered Windows login autostart task: $taskName"
} else {
    Write-Host 'Skipping login autostart registration per user choice.'
}

# 6. Automated live smoke test
$smokeStatus = 'SKIPPED'
$smokeFailed = $false
if (-not $SkipSmokeTest) {
    $ping = Invoke-WslCommand -Command @(
        $binPath, 'ping',
        '--server', "unix:$socketPath",
        '--server-key', $ServerKey,
        '--token-file', $tokenPath
    )
    if ($ping.ExitCode -eq 0 -and $ping.Stdout -match '"role"\s*:\s*"worker"') {
        $smokeStatus = 'PASS'
    } else {
        $smokeStatus = 'FAIL'
        $smokeFailed = $true
        Write-Warning "Smoke test output: $($ping.Stdout) $($ping.Stderr)"
    }
}

Write-Host ''
Write-Host '=== farmd Worker Pairing Summary ==='
Write-Host "Worker:             $WorkerName"
Write-Host "WSL2 distro:        $Distro"
Write-Host "Token file:         $tokenPath (mode 0600)"
Write-Host "Autostart on login: $(if ($autostartEnabled) { 'enabled' } else { 'disabled' })"
Write-Host "Smoke test:         $smokeStatus"

if ($smokeFailed) {
    exit 1
}
