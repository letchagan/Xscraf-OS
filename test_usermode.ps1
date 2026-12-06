# AetherOS automated user-mode (ring 3) test.
# Boots the kernel in QEMU, types `usertest` on the serial console (COM1 over TCP) and
# checks: syscalls from ring 3, timer interrupts in ring 3, write() output (sanitized),
# and that every attack program (kernel memory access, privileged instructions, NX
# execution, bad pointers, SYSRET-flaw return address) is stopped without harming the kernel.
# Also checks capability enforcement and message passing (send/receive) between ring 3 and the kernel.
#
# Examples:
#   powershell -ExecutionPolicy Bypass -File .\test_usermode.ps1                       # WHPX, default CPU
#   powershell -ExecutionPolicy Bypass -File .\test_usermode.ps1 -Accel tcg -Cpu max   # SMEP/SMAP enabled
#   (WHPX cannot run -cpu max: QEMU reports "WHPX: Unexpected VP exit code 4".)
param(
    [string]$Accel = "whpx",
    [string]$Cpu = "",
    [int]$Port = 5557,
    [int]$TimeoutSec = 120
)

$ErrorActionPreference = "Stop"

$repo = $PSScriptRoot
$bootImg = Join-Path $repo "target\x86_64-aether_kernel\debug\bootimage-aether_kernel.bin"
$qemu = (Get-Command qemu-system-x86_64 -ErrorAction SilentlyContinue).Source
if (-not $qemu) { $qemu = "D:\Program Files\qemu\qemu-system-x86_64.exe" }

if (-not (Test-Path -LiteralPath $bootImg)) {
    Write-Error "Bootimage not found: $bootImg. Run 'cargo bootimage' first."
    exit 1
}

# Stop only leftover QEMU instances running THIS boot image (not unrelated VMs).
Get-CimInstance Win32_Process -Filter "Name = 'qemu-system-x86_64.exe'" -ErrorAction SilentlyContinue |
    Where-Object { $_.CommandLine -and $_.CommandLine.Contains($bootImg) } |
    ForEach-Object { Stop-Process -Id $_.ProcessId -Force }

$qemuArgs = @(
    "-m", "128M",
    "-accel", $Accel,
    "-drive", "format=raw,file=$bootImg",
    "-serial", "tcp:127.0.0.1:${Port},server,nowait",
    "-display", "none",
    "-no-reboot"
)
if ($Cpu) { $qemuArgs += @("-cpu", $Cpu) }

Write-Host "[TEST] Starting QEMU (accel=$Accel cpu=$(if ($Cpu) { $Cpu } else { 'default' }))..."
$proc = Start-Process -FilePath $qemu -ArgumentList $qemuArgs -PassThru -WindowStyle Hidden

$client = $null
$output = New-Object System.Text.StringBuilder
try {
    for ($i = 0; $i -lt 40 -and -not $client; $i++) {
        Start-Sleep -Milliseconds 250
        try { $client = [System.Net.Sockets.TcpClient]::new("127.0.0.1", $Port) } catch { }
    }
    if (-not $client) { throw "could not connect to QEMU serial port $Port" }
    $stream = $client.GetStream()
    $buf = New-Object byte[] 65536

    function Read-Until([string]$pattern, [int]$timeoutMs) {
        $sw = [System.Diagnostics.Stopwatch]::StartNew()
        while ($sw.ElapsedMilliseconds -lt $timeoutMs) {
            while ($stream.DataAvailable) {
                $n = $stream.Read($buf, 0, $buf.Length)
                [void]$output.Append([System.Text.Encoding]::ASCII.GetString($buf, 0, $n))
            }
            if ($output.ToString() -match $pattern) { return $true }
            if ($proc.HasExited) { return $false }
            Start-Sleep -Milliseconds 50
        }
        return $false
    }

    if (-not (Read-Until 'xscraf> ' ($TimeoutSec * 1000))) { throw "kernel did not reach the shell prompt" }
    $cmd = [System.Text.Encoding]::ASCII.GetBytes("usertest`r")
    $stream.Write($cmd, 0, $cmd.Length)
    if (-not (Read-Until 'usertest: (PASS|FAIL)[^\r\n]*\r?\n' ($TimeoutSec * 1000))) { throw "usertest did not finish (kernel crash?)" }
    # The shell must still respond afterwards (kernel survived every program).
    $cmd = [System.Text.Encoding]::ASCII.GetBytes("echo alive-after-usertest`r")
    $stream.Write($cmd, 0, $cmd.Length)
    if (-not (Read-Until '\nalive-after-usertest' 10000)) { throw "shell not responding after usertest" }
}
catch {
    Write-Host "[TEST] FAIL: $_"
    $text = $output.ToString()
    if ($text) { Write-Host "--- serial output ---"; Write-Host $text }
    exit 1
}
finally {
    if ($client) { $client.Close() }
    if (-not $proc.HasExited) { Stop-Process -Id $proc.Id -Force }
}

$text = $output.ToString()
$start = $text.IndexOf("xscraf> usertest")
if ($start -ge 0) { Write-Host $text.Substring($start).TrimEnd() }

$failed = [regex]::Matches($text, '\[FAIL\]').Count
$passed = [regex]::Matches($text, '\[PASS\]').Count
$problems = @()
if ($text -notmatch 'usertest: PASS') { $problems += "usertest did not report PASS" }
if ($failed -gt 0) { $problems += "$failed failed checks" }
if ($passed -eq 0) { $problems += "no checks ran" }
# Program output must arrive, with the ESC byte replaced by '?'.
if (-not $text.Contains("Hello from ring 3! ?[2J")) { $problems += "ring-3 write() output missing or not sanitized" }
# No raw ESC from user programs may reach the host terminal (the kernel itself sends none).
if ($text.Contains([string][char]27)) { $problems += "raw ESC byte reached the serial console" }

if ($problems.Count -eq 0) {
    Write-Host "[TEST] PASS ($passed checks)"
    exit 0
}
Write-Host "[TEST] FAIL: $($problems -join '; ')"
exit 1
