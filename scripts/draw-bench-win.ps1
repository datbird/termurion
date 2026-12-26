# Draw-speed benchmark for Windows: CPU and memory of Termurion, Windows Terminal and WezTerm
# for the same window grid and the same output, with and without a render plugin (effect).
# Run it ON the machine it measures, in the signed-in desktop session (over ssh a window cannot
# open on the desktop; start it from a session on that desktop, or a scheduled task). It runs
# under Windows PowerShell 5.1 and PowerShell 7. Same workloads, columns and output layout as
# scripts/draw-bench (the macOS bench), so the tables compare directly.
#
#   cpu%   CPU time of the config's own processes per wall second: the app, its session host and the
#          OpenConsole (or conhost) its ConPTY started, found by parentage from the config's own launch,
#          never by name (a terminal the owner runs is never counted); the writer shell is left out
#   cyc%   the same CPU counted in CPU cycles (QueryProcessCycleTime summed over those processes, turned into
#          % of one core with the TSC rate measured at start). cpu% is charged in 15.6 ms clock ticks and swings
#          by about 1.5 points on a run of 4% of a core; use cyc% for rows under about 10%
#   ws%    the same for dwm.exe (the compositor; the column keeps draw-bench's name)
#   dwm%   dwm.exe's CPU over the run minus dwm's own CPU over the -BaseSecs seconds just before it: the
#          compositor's cost of the run itself. Shown beside cpu%, never added to it
#   fps    frames presented, counted by PresentMon when it is found (-PresentMon, or on PATH);
#          Termurion keeps no frame log on disk, so without PresentMon the column is "-"
#   MB/s   bytes the workload got into the console (only the flood is limited by the terminal)
#   other% CPU of every other process during the run (noise; protected processes cannot be read). A run is
#          repeated when it was higher than the same measure over the -BaseSecs (4) seconds before it by
#          more than -NoisePct (100): a steady load does not count, a burst does
#   RSS MB working set of the terminal's processes at the run's end (Windows trims it, so it swings)
#   Private MB their private bytes at the run's end (what they really hold; compare builds by this)
# Workloads (identical to draw-bench): idle, stream20, claude, flood. -Workloads picks some.
# The workload program runs inside the terminal, as a shell script (writer in the shell it starts);
# the driver times it from outside with process counters.
# Configs: termurion, termurion-fx (Lightning), termurion-fx-<id> for each shipped render plugin
# (aurora cyber embers fireworks glitch hologram katana lightning mecha neon phosphor shockwave
# teleport), windows-terminal, wezterm. Every Termurion config sets Effects animation to Smooth
# (60 frames/s). A terminal that is not installed is skipped with a line saying so.
#
# windows-terminal: the real WindowsTerminal.exe, not the wt alias. A Windows Terminal started normally hands
# its window to the owner's running one (one process for every window), so its CPU could not be told from the
# owner's; an elevated one is a process of its own. So this config needs an elevated bench (a scheduled task
# with highest privileges, or an administrator shell on the desktop) and is skipped with a line saying so
# otherwise. Everything an elevated bench starts is elevated, in every config alike.
# Window: 220 columns by 63 rows for every terminal. Windows Terminal and WezTerm get it from their
# command line; Termurion from its Default profile (it picks its own place).
# Termurion is -Termurion PATH (an exe, or the folder holding termurion.exe), else
# $env:DRAW_BENCH_TERMURION, else %LOCALAPPDATA%\Programs\Termurion, so two builds can be compared.
# Safety: it refuses to start while any process it would measure is already running (it only ever
# stops what it started, by pid), unless -KillExisting is given (it lists the pids it stops and stops
# exactly those). Every process it starts is written (pid and start time) to
# %LOCALAPPDATA%\draw-bench-backup-started.pids; the next start stops only those still running with
# the same start time, so a bench killed outright leaves no terminal behind and no other terminal is touched. Every Termurion setting it touches is
# saved first, in %LOCALAPPDATA%\draw-bench-backup with an IN-PROGRESS marker (when the bench
# started), and put back on every way out the language allows (exit, error, Ctrl-C). If the process
# is killed outright (a scheduled task stopped, Stop-Process, a crash) the marker stays and the next
# start restores that backup first. A copy of the last clean config stays in
# %LOCALAPPDATA%\draw-bench-backup-lastclean (only a clean config replaces it): a config found in bench
# state is never backed up, and is repaired from that copy (no copy: it refuses to run).
# Work files live in %LOCALAPPDATA%\draw-bench.
#
# One session can also compare builds, settings and the ceiling (interleave them in one command):
#   termurion-base    the build from -Baseline PATH (an exe or its folder) / $env:DRAW_BENCH_BASELINE,
#                     default %LOCALAPPDATA%\Programs\Termurion-1.1.12; the plain `termurion` is -Termurion's build
#   termurion-nohost  RunJobsInServers = false      termurion-relay / termurion-direct
#                     ReadSessionOutputInApp = false / true
#   pty-ceiling       the flood writer under `pty-ceiling` (-Ceiling PATH / $env:DRAW_BENCH_CEILING, else
#                     %LOCALAPPDATA%\draw-bench\pty-ceiling.exe, else target\release\pty-ceiling.exe of the
#                     checkout), on the ConPTY beside the plain termurion build: what any terminal could
#                     read. Flood only; needs no window.
# -Set "Key=value;Key=value" (or $env:DRAW_BENCH_SET) adds global settings to every Termurion config of the run
# except termurion-base: the 1.1.12 build may not know the keys, so it gets only -SetBase (DRAW_BENCH_SET_BASE).
# A key given twice keeps its last value (the config's own setting last of all).
# Each config starts with its own session host: the previous config's processes are stopped by pid.
# Usage: scripts/draw-bench-win.ps1 [-Secs N] [-Passes N] [-Out DIR] [-Termurion PATH] [-Baseline PATH] [-Ceiling PATH] [-Set S]
#            [-PresentMon PATH] [-WezTerm PATH] [-Workloads a,b] [-NoisePct N] [-DryRun] [-KillExisting] [CONFIG...]
param(
    [int]$Secs = 20,
    [int]$Passes = 1,
    [string]$Out = '',
    [string]$Termurion = $env:DRAW_BENCH_TERMURION,
    [string]$Baseline = $env:DRAW_BENCH_BASELINE,
    [string]$Ceiling = $env:DRAW_BENCH_CEILING,
    [string]$Set = $env:DRAW_BENCH_SET,
    [string]$SetBase = $env:DRAW_BENCH_SET_BASE,
    [string]$PresentMon = '',
    [string]$WezTerm = '',
    [string[]]$Workloads = @(),
    [switch]$DryRun,
    [switch]$KillExisting,
    # A run is noisy when the other processes used more than this much CPU (% of one core) than they did in
    # the seconds before it started: a steady load does not count, only a burst does. The background on a
    # busy machine swings by 50 to 100 points between two 20 s windows, so a gate below that never passes.
    [double]$NoisePct = 100,
    [double]$BaseSecs = 4,
    [string]$Effects = '3',
    [Parameter(Position = 0, ValueFromRemainingArguments = $true)][string[]]$Config = @()
)
$ErrorActionPreference = 'Stop'
[Threading.Thread]::CurrentThread.CurrentCulture = [Globalization.CultureInfo]::InvariantCulture

$fxIds = 'aurora', 'cyber', 'embers', 'fireworks', 'glitch', 'hologram', 'katana', 'lightning', 'mecha', 'neon', 'phosphor', 'shockwave', 'teleport'
$COLS = 220; $ROWS = 63; $X = 60; $Y = 40
# powershell -File hands a,b over as one string: split on commas so -Workloads a,b works there too.
$Workloads = @($Workloads | ForEach-Object { $_ -split ',' } | Where-Object { $_ })
if ($Workloads.Count -eq 0) { if ($env:DRAW_BENCH_WL) { $Workloads = $env:DRAW_BENCH_WL -split '\s+' } else { $Workloads = 'idle', 'stream20', 'claude', 'flood' } }
if ($Config.Count -eq 0) {
    $Config = @('termurion') + @($fxIds | ForEach-Object { "termurion-fx-$_" }) + @('windows-terminal', 'wezterm')
}
foreach ($c in $Config) {
    if ($c -notmatch '^(termurion|termurion-base|termurion-nohost|termurion-relay|termurion-direct|termurion-fx|termurion-fx-[a-z0-9_-]+|pty-ceiling|windows-terminal|wezterm)$') {
        Write-Error "usage: draw-bench-win.ps1 [-Secs N] [-Passes N] [-Out DIR] [-Termurion PATH] [-Baseline PATH] [-Ceiling PATH] [-Set S] [-DryRun] [termurion|termurion-base|termurion-nohost|termurion-relay|termurion-direct|termurion-fx|termurion-fx-<id>|pty-ceiling|windows-terminal|wezterm ...]"
        exit 2
    }
}

$work = Join-Path $env:LOCALAPPDATA 'draw-bench'
$here = if ($PSScriptRoot) { $PSScriptRoot } else { (Get-Location).Path }
$repo = Split-Path -Parent $here
if (-not (Test-Path -LiteralPath (Join-Path $repo 'Cargo.toml'))) { $repo = '' }
if (-not $Out) {
    $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
    $Out = if ($repo) { Join-Path $repo "target\draw-bench\$stamp" } else { Join-Path $work "runs\$stamp" }
}

# --- what is installed -----------------------------------------------------------------------

function Find-Termurion($given, $default) {
    $c = if ($given) { $given } else { Join-Path $env:LOCALAPPDATA $default }
    if (Test-Path -LiteralPath $c -PathType Container) { $c = Join-Path $c 'termurion.exe' }
    if (Test-Path -LiteralPath $c -PathType Leaf) { return (Resolve-Path -LiteralPath $c).Path }
    return $null
}
function Find-Ceiling {
    $cands = @($Ceiling, (Join-Path $env:LOCALAPPDATA 'draw-bench\pty-ceiling.exe'))
    if ($repo) { $cands += (Join-Path $repo 'target\release\pty-ceiling.exe') }
    foreach ($c in $cands) { if ($c -and (Test-Path -LiteralPath $c -PathType Leaf)) { return (Resolve-Path -LiteralPath $c).Path } }
    return $null
}
# The ceiling is only meaningful for the flood.
function Workloads-For($cfg) { if ($cfg -eq 'pty-ceiling') { return @('flood') } else { return $Workloads } }
function Find-Exe($name, $given, $extra) {
    if ($given -and (Test-Path -LiteralPath $given -PathType Leaf)) { return $given }
    $cmd = Get-Command $name -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($cmd) { return $cmd.Source }
    foreach ($p in $extra) { if ($p -and (Test-Path -LiteralPath $p -PathType Leaf)) { return $p } }
    return $null
}
function Program-For($cfg) {
    if ($cfg -eq 'termurion-base') { return Find-Termurion $Baseline 'Programs\Termurion-1.1.12' }
    if ($cfg -like 'termurion*') { return Find-Termurion $Termurion 'Programs\Termurion' }
    if ($cfg -eq 'pty-ceiling') { return Find-Ceiling }
    if ($cfg -eq 'windows-terminal') { return Wt-Exe }
    if ($cfg -eq 'wezterm') { return Find-Exe 'wezterm-gui.exe' $WezTerm @((Join-Path $env:ProgramFiles 'WezTerm\wezterm-gui.exe')) }
}
# The real WindowsTerminal.exe of the installed package. The wt.exe alias hands the command to a running
# Windows Terminal, whose windows all live in one process; the bench needs its own process.
function Wt-Exe {
    $pkg = Get-AppxPackage -Name Microsoft.WindowsTerminal -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($pkg) { $e = Join-Path $pkg.InstallLocation 'WindowsTerminal.exe'; if (Test-Path -LiteralPath $e) { return $e } }
    return $null
}
function Is-Elevated { return ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator) }
function Skip-Reason($cfg) {
    if ($cfg -eq 'windows-terminal' -and (Program-For $cfg) -and -not (Is-Elevated)) { return 'needs an elevated bench: an unelevated Windows Terminal joins the running one, so its CPU could not be told from the owner windows (run the task with highest privileges)' }
    if (Program-For $cfg) { return '' }
    if ($cfg -eq 'termurion-base') { return 'no 1.1.12 build found (use -Baseline PATH)' }
    if ($cfg -eq 'pty-ceiling') { return 'pty-ceiling is not built (cargo build --release --bin pty-ceiling, then -Ceiling PATH)' }
    if ($cfg -like 'termurion*') { return 'no Termurion found (use -Termurion PATH)' }
    return "$cfg is not installed"
}
$allNames = 'termurion', 'termurion-host', 'WindowsTerminal', 'wt', 'wezterm-gui', 'wezterm', 'wezterm-mux-server', 'OpenConsole'
$presentMonExe = Find-Exe 'PresentMon*.exe' $PresentMon @()

# The settings.toml a Termurion config runs with: Effects animation = -Effects (default 3, Smooth;
# 'default' leaves the build's own default), no saved window frame to override the grid, then -Set and
# the config's own setting. A key given twice keeps its last value (TOML refuses a repeat).
function Settings-Lines($cfg, $savedPath) {
    $raw = New-Object Collections.Generic.List[string]
    $user = if ($cfg -eq 'termurion-base') { $SetBase } else { $Set }
    foreach ($kv in ($user -split ';')) { if ($kv.Trim()) { $raw.Add(($kv.Trim() -replace '\s*=\s*', ' = ')) } }
    switch ($cfg) {
        'termurion-nohost' { $raw.Add('RunJobsInServers = false') }
        'termurion-relay' { $raw.Add('ReadSessionOutputInApp = false') }
        'termurion-direct' { $raw.Add('ReadSessionOutputInApp = true') }
    }
    # Last one per key wins; the order of the survivors is kept.
    $seen = @{}; $extra = New-Object Collections.Generic.List[string]
    for ($i = $raw.Count - 1; $i -ge 0; $i--) {
        $k = ($raw[$i] -split ' = ')[0]
        if (-not $seen.ContainsKey($k)) { $seen[$k] = $true; $extra.Insert(0, $raw[$i]) }
    }
    $drop = @{ EffectsAnimation = $true }
    foreach ($k in $seen.Keys) { $drop[$k] = $true }
    $s = New-Object Collections.Generic.List[string]
    $s.Add('[settings]'); if ($Effects -ne 'default' -and -not $seen.ContainsKey('EffectsAnimation')) { $s.Add("EffectsAnimation = $Effects") }
    foreach ($e in $extra) { $s.Add($e) }
    # The saved [settings] table minus the keys set here; keys of other tables are never dropped.
    $tbl = ''
    if (Test-Path -LiteralPath $savedPath) {
        foreach ($l in (Get-Content -LiteralPath $savedPath)) {
            if ($l -match '^\[settings\.SavedWindowFrames\]') { break }
            if ($l -match '^\[') { $tbl = $l }
            if ($l -eq '[settings]') { continue }
            if (($tbl -eq '' -or $tbl -eq '[settings]') -and $drop.ContainsKey((($l -split ' = ')[0]))) { continue }
            $s.Add($l)
        }
    }
    return $s
}

# --- the plan --------------------------------------------------------------------------------

Write-Output "draw-bench-win plan: ${Secs}s runs, $Passes pass(es), window ${COLS}x${ROWS}, workloads: $($Workloads -join ' ')"
Write-Output "work dir $work, results in $Out"
Write-Output ("frames/s: " + $(if ($presentMonExe) { "PresentMon ($presentMonExe)" } else { 'not measured (no PresentMon; printed as "-")' }))
$planRuns = 0; $planSkip = 0; $planWl = 0
foreach ($cfg in $Config) {
    $r = Skip-Reason $cfg
    if ($r) { Write-Output "  skip  ${cfg}: $r"; $planSkip++; continue }
    Write-Output "  run   $cfg ($(Program-For $cfg)): $((Workloads-For $cfg) -join ' ')"
    # What a dry run shows of the settings a run would write (over the live file; nothing is written).
    if ($DryRun -and $cfg -like 'termurion*') { Write-Output "        settings.toml: $(((Settings-Lines $cfg (Join-Path $env:APPDATA 'Termurion\settings.toml')) -join ' | '))" }
    $planRuns++; $planWl += (Workloads-For $cfg).Count
}
Write-Output ("runs: {0} measured runs ({1} configs x {2} passes), {3} config(s) skipped" -f ($planWl * $Passes), $planRuns, $Passes, $planSkip)
Write-Output "each run waits for a quiet machine (no build), measures ${Secs}s, repeats up to 8 times if noisy"

# --- settings, saved and put back ----------------------------------------------------------
# What the bench changes is copied to $backup first and $backup\IN-PROGRESS says a bench is
# running. Restore-Backup puts it all back and removes the marker only when every file went back.

$tcfg = if ($env:DRAW_BENCH_CFG) { $env:DRAW_BENCH_CFG } else { Join-Path $env:APPDATA 'Termurion' }
$backup = if ($env:DRAW_BENCH_BACKUP) { $env:DRAW_BENCH_BACKUP } else { Join-Path $env:LOCALAPPDATA 'draw-bench-backup' }
$lastClean = "$backup-lastclean"
$saved = Join-Path $backup 'files'
$marker = Join-Path $backup 'IN-PROGRESS'
$files = 'profiles.toml', 'settings.toml', 'state'

function Restore-Backup {
    $ok = $true
    foreach ($f in $files) {
        $s = Join-Path $saved $f; $t = Join-Path $tcfg $f
        try {
            if (Test-Path -LiteralPath "$s.absent") { Remove-Item -LiteralPath $t -Force -ErrorAction SilentlyContinue }
            else { New-Item -ItemType Directory -Force -Path $tcfg | Out-Null; Copy-Item -LiteralPath $s $t -Force -ErrorAction Stop }
        } catch { $ok = $false; [Console]::Error.WriteLine("draw-bench-win: could not put back ${f}: $($_.Exception.Message)") }
    }
    if ($ok) { Remove-Item -LiteralPath $marker -Force -ErrorAction SilentlyContinue }
    return $ok
}

# Bench state: the Default profile runs the bench shell. Such a config is never backed up, and one
# found at start is repaired from the last clean copy (kept beside the backup, only a clean config
# replaces it).
function Test-BenchState([string]$dir = $tcfg) {
    $p = Join-Path $dir 'profiles.toml'
    return [bool]((Test-Path -LiteralPath $p) -and (Select-String -LiteralPath $p -Pattern 'draw-bench\\+shell\.ps1' -Quiet))
}
function Repair-FromClean {
    if (-not (Test-Path -LiteralPath (Join-Path $lastClean 'OK')) -or (Test-BenchState $lastClean)) { return $false }
    foreach ($f in $files) {
        $s = Join-Path $lastClean $f; $t = Join-Path $tcfg $f
        try {
            if (Test-Path -LiteralPath "$s.absent") { Remove-Item -LiteralPath $t -Force -ErrorAction SilentlyContinue }
            else { New-Item -ItemType Directory -Force -Path $tcfg | Out-Null; Copy-Item -LiteralPath $s $t -Force -ErrorAction Stop }
        } catch { return $false }
    }
    return (-not (Test-BenchState))
}
function Keep-Clean {
    $new = "$lastClean.new"
    if (Test-Path -LiteralPath $new) { Remove-Item -LiteralPath $new -Recurse -Force }
    New-Item -ItemType Directory -Force -Path $new | Out-Null
    foreach ($f in $files) {
        Copy-Item -LiteralPath (Join-Path $saved $f) (Join-Path $new $f) -Force -ErrorAction Stop
        if (Test-Path -LiteralPath (Join-Path $saved "$f.absent")) { New-Item -ItemType File -Force -Path (Join-Path $new "$f.absent") | Out-Null }
    }
    'ok' | Set-Content -Encoding ASCII (Join-Path $new 'OK')
    if (Test-Path -LiteralPath $lastClean) { Remove-Item -LiteralPath $lastClean -Recurse -Force }
    Rename-Item -LiteralPath $new -NewName (Split-Path $lastClean -Leaf)
}

# --- the processes the bench started ----------------------------------------------------------
# One line per process: pid and its start time (FileTime). Only these are ever stopped, and only
# while the pid still has that start time (a reused pid does not match).
$pidFile = "$backup-started.pids"
function Start-Of($p) { try { return $p.StartTime.ToFileTimeUtc() } catch { return $null } }
function Track-Process($p) {
    $t = Start-Of $p
    if (-not $t) { return }
    $line = "$($p.Id) $t"
    if (-not (@(Get-Content -LiteralPath $pidFile -ErrorAction SilentlyContinue) -contains $line)) { Add-Content -Encoding ASCII -LiteralPath $pidFile -Value $line }
}
function Tracked-Live {
    $live = @()
    if (-not (Test-Path -LiteralPath $pidFile)) { return $live }
    foreach ($l in (Get-Content -LiteralPath $pidFile -ErrorAction SilentlyContinue)) {
        $f = "$l".Trim().Split(' ')
        if ($f.Count -lt 2) { continue }
        $p = Get-Process -Id ([int]$f[0]) -ErrorAction SilentlyContinue
        if ($p -and "$(Start-Of $p)" -eq $f[1]) { $live += $p }
    }
    return $live
}
# Records a started process and everything below it (the session host, OpenConsole, the shell).
function Track-Tree($root) {
    Track-Process $root
    $known = @{ [int]$root.Id = $true }
    $all = @(Get-CimInstance Win32_Process -ErrorAction SilentlyContinue)
    do {
        $grew = $false
        foreach ($c in $all) {
            if ($known.ContainsKey([int]$c.ProcessId) -or -not $known.ContainsKey([int]$c.ParentProcessId)) { continue }
            $known[[int]$c.ProcessId] = $true; $grew = $true
            $p = Get-Process -Id ([int]$c.ProcessId) -ErrorAction SilentlyContinue
            if ($p) { Track-Process $p }
        }
    } while ($grew)
}
# The processes above the bench shell that belong to its terminal (OpenConsole, the app, wt): walks up by
# ParentProcessId, only through bench-named processes, never past the bench itself or a process that was
# already running before the bench (a terminal opened by hand is never recorded).
function Track-Ancestors($shellPid) {
    $all = @(Get-CimInstance Win32_Process -ErrorAction SilentlyContinue)
    $id = [int]$shellPid
    for ($hop = 0; $hop -lt 8; $hop++) {
        $row = $all | Where-Object { $_.ProcessId -eq $id } | Select-Object -First 1
        if (-not $row) { return $id }
        $par = [int]$row.ParentProcessId
        if ($par -eq $PID -or $script:keep.ContainsKey($par)) { return $id }
        $prow = $all | Where-Object { $_.ProcessId -eq $par } | Select-Object -First 1
        if (-not $prow -or ($allNames -notcontains ($prow.Name -replace '\.exe$', ''))) { return $id }
        $p = Get-Process -Id $par -ErrorAction SilentlyContinue
        $c = Get-Process -Id $id -ErrorAction SilentlyContinue
        # A parent that started after its child is a reused pid, not the parent.
        if (-not $p -or -not $c -or (Start-Of $p) -gt (Start-Of $c)) { return $id }
        Track-Process $p
        $id = $par
    }
    return $id
}
# Stops exactly the tracked processes that still run, then empties the file.
function Stop-Tracked {
    $live = @(Tracked-Live)
    foreach ($p in $live) { try { $p.Kill() } catch {} }
    if ($live.Count) { [Console]::Error.WriteLine("draw-bench-win: stopped $($live.Count) process(es) the bench started (pids $(($live | ForEach-Object { $_.Id }) -join ' '))") }
    if (Test-Path -LiteralPath $pidFile) { Clear-Content -LiteralPath $pidFile }
}

# One bench at a time: a marker whose pid still runs with the recorded start time is a live bench, and this
# start (a dry run too) refuses before it restores or stops anything of that run.
# A process we cannot read the start time of (an elevated bench seen from a plain shell) counts as live.
if (Test-Path -LiteralPath $marker) {
    $mk = "$((Get-Content -LiteralPath $marker -ErrorAction SilentlyContinue) -join ' ')"
    if ($mk -match ' pid (\d+)') {
        $mpid = [int]$Matches[1]
        $rec = if ($mk -match ' start (\d+)') { $Matches[1] } else { '' }
        $lp = Get-Process -Id $mpid -ErrorAction SilentlyContinue
        if ($lp -and $mpid -ne $PID) {
            $st = Start-Of $lp
            $live = -not ($st -and $rec -and "$st" -ne $rec)
            if ($live -and -not $rec -and $lp.ProcessName -notmatch '^(powershell|pwsh)$') { $live = $false }
            if ($live) { [Console]::Error.WriteLine("draw-bench-win: a bench is already running (pid $mpid)"); exit 3 }
        }
    }
}
# An earlier run that was killed left its marker: stop what it left running (by pid and start time),
# then put its saved settings back before anything else.
if (Test-Path -LiteralPath $marker) {
    Stop-Tracked
    [Console]::Error.WriteLine("draw-bench-win: an earlier bench died ($((Get-Content -LiteralPath $marker -ErrorAction SilentlyContinue) -join ' ')); restoring its saved settings first")
    if (Restore-Backup) { [Console]::Error.WriteLine('draw-bench-win: earlier settings restored') }
    else { [Console]::Error.WriteLine("draw-bench-win: could not restore the earlier backup in $backup; fix that first"); exit 2 }
}

# A config still in bench state (a bad restore, a poisoned backup) is repaired from the last clean copy.
# No bench runs here (checked above), so it cannot be a live bench's.
if (Test-BenchState) {
    [Console]::Error.WriteLine('draw-bench-win: the Termurion config is in bench state and no bench runs; repairing it from the last clean copy')
    if (Repair-FromClean) { [Console]::Error.WriteLine('draw-bench-win: config repaired') }
    else { [Console]::Error.WriteLine("draw-bench-win: no clean copy to repair from in $lastClean; refusing to run. Fix the config by hand."); exit 2 }
}

# What an earlier, killed bench left running (by pid and start time only).
Stop-Tracked
if ($DryRun) { Write-Output 'dry run: nothing was started or changed (apart from putting back what a killed bench left)'; exit 0 }

# --- from here on it touches the machine ---------------------------------------------------

# Processes of these names that were already running are not ours: leave them alone and do not count them.
$script:keep = @{}
foreach ($n in $allNames) {
    foreach ($p in @(Get-Process -Name $n -ErrorAction SilentlyContinue)) { $script:keep[$p.Id] = $true }
}
if ($KillExisting -and $script:keep.Count) {
    [Console]::Error.WriteLine("draw-bench-win: -KillExisting: stopping pids $(($script:keep.Keys | Sort-Object) -join ' ')")
    foreach ($id in @($script:keep.Keys)) { Stop-Process -Id $id -Force -ErrorAction SilentlyContinue }
    $script:keep = @{}
}
if ($KillExisting) { Start-Sleep 1 }
if ($script:keep.Count) { [Console]::Error.WriteLine("draw-bench-win: leaving $($script:keep.Count) already running process(es) alone (pids $(($script:keep.Keys | Sort-Object) -join ' '))") }
New-Item -ItemType Directory -Force -Path $work, $Out | Out-Null
$results = Join-Path $Out 'results.tsv'
"config`tworkload`tpass`twall_s`tcpu_pct`tws_pct`tfps`tmb_s`tother_pct`tfront`tnote`trss_mb`tdwm_net_pct`tcpu_cyc_pct`tpriv_mb" | Set-Content -Encoding ASCII $results
$utf8 = New-Object Text.UTF8Encoding($false)

# The shell the terminal runs: it waits for a go file, runs the workload from the driver's
# command, and reports the bytes written. The workloads are the same as draw-bench's writer.pl.
$shell = @'
param([string]$Name, [string]$Once = '', [double]$OnceSecs = 0)
$ErrorActionPreference = 'Stop'
# The workload text has non-ASCII characters (box lines, spinner) and goes out as UTF-8 bytes. Console
# output code page 65001 makes the console read them as UTF-8; on any other page they show as mojibake
# about three times wider, wrap, and a redraw frame scrolls. Every bench shell sets it, for every workload.
[Console]::OutputEncoding = New-Object Text.UTF8Encoding($false)
try { & "$env:SystemRoot\System32\chcp.com" 65001 | Out-Null } catch {}
$B = $PSScriptRoot
$esc = [string][char]27
$out = [Console]::OpenStandardOutput()
$enc = New-Object Text.UTF8Encoding($false)
$script:bytes = 0
$script:seed = [long]7
function Put([string]$s) { $b = $enc.GetBytes($s); $out.Write($b, 0, $b.Length); $out.Flush(); $script:bytes += $b.Length }
function Rnd { $script:seed = ($script:seed * 1103515245 + 12345) % 2147483648; return $script:seed }
$words = 'the renderer keeps each row it built and draws only what changed since the last frame while a spinner turns and new text arrives below the fold of a long answer about glyph atlases instanced quads damage regions frame pacing and the cost of a shader at full retina size'.Split(' ')
function Prose([int]$want) {
    $sb = New-Object Text.StringBuilder
    while ($sb.Length -lt $want) { [void]$sb.Append($words[(Rnd) % $words.Count]).Append(' ') }
    return $sb.ToString().Substring(0, $want)
}
function Pause([double]$until, $sw) { $ms = ($until - $sw.Elapsed.TotalSeconds) * 1000; if ($ms -gt 1) { [Threading.Thread]::Sleep([int]$ms) } }
# The flood's 1 MB block of colored text, built once before the shell says it is ready, so a run's
# whole wall time is the write loop (no seconds of block building diluting CPU or MB/s).
function Build-Block {
    $sb = New-Object Text.StringBuilder
    $i = 0
    while ($sb.Length -lt 1000000) {
        $i++
        [void]$sb.AppendFormat("{0:D7} $esc[3{1}m{2}$esc[0m {3}`r`n", $i, (1 + $i % 6), 'flood', (Prose (40 + (Rnd) % 80)))
    }
    $script:block = $enc.GetBytes($sb.ToString())
}
function Run-Workload([string]$mode, [double]$secs) {
    $script:bytes = 0; $script:loop = 0.0
    $sw = [Diagnostics.Stopwatch]::StartNew()
    switch ($mode) {
        'idle' { Start-Sleep -Milliseconds ([int]($secs * 1000)) }
        'stream20' {
            $n = 0
            while ($sw.Elapsed.TotalSeconds -lt $secs) {
                $n++
                Put ('{0:D6} {1}[1m{2}{1}[0m {3}' -f $n, $esc, 'line', (Prose (60 + (Rnd) % 50))) ; Put "`r`n"
                Pause ($n * 0.05) $sw
            }
        }
        'claude' {
            $spin = @([string][char]0x00B7, [string][char]0x2722, [string][char]0x2733, [string][char]0x2736, [string][char]0x273B, [string][char]0x273D)
            $h = ([string][char]0x2500) * 118
            $dim = "$esc[2m"; $rst = "$esc[0m"
            Put "`r`n`r`n`r`n`r`n"
            $tick = 0
            while ($sw.Elapsed.TotalSeconds -lt $secs) {
                $s = "`r$esc[2A$esc[J"
                if ($tick % 2 -eq 0) { $s += "$esc[38;5;252m" + (Prose (70 + (Rnd) % 40)) + "$rst`r`n" }
                $s += ("$esc[38;5;174m{0}$rst $esc[38;5;174mThinking{6}$rst $dim({1}s {2} {3} {4:N1}k tokens {2} esc to interrupt)$rst`r`n" -f $spin[$tick % 6], [int][math]::Floor($tick / 10), [char]0x00B7, [char]0x2191, (0.1 * $tick), 0, [char]0x2026)
                $s += "$dim" + [char]0x256D + $h + [char]0x256E + "$rst`r`n"
                $s += "$dim" + [char]0x2502 + "$rst > " + (' ' * 115) + "$dim" + [char]0x2502 + "$rst`r`n"
                $s += "$dim" + [char]0x2570 + $h + [char]0x256F + "$rst"
                $s += "$esc[1A`r$esc[4C"
                Put $s
                $tick++
                Pause ($tick * 0.1) $sw
            }
        }
        'flood' {
            if (-not $script:block) { Build-Block }
            if ($Once) { Set-Content -Encoding ASCII (Join-Path $B "start.$Name") $PID }
            $sw.Restart()
            $block = $script:block
            while ($sw.Elapsed.TotalSeconds -lt $secs) { $out.Write($block, 0, $block.Length); $out.Flush(); $script:bytes += $block.Length }
        }
    }
    # The flood's clock restarted after the block was built, so this is the write loop alone.
    $script:loop = $sw.Elapsed.TotalSeconds
}
# -Once: run one workload straight away (under pty-ceiling), report like a go file does, and leave.
if ($Once) {
    if ($Once -eq 'flood') { Build-Block }
    Run-Workload $Once $OnceSecs
    Set-Content -Encoding ASCII (Join-Path $B "done.$Name") ("{0} {1:R}" -f $script:bytes, $script:loop)
    exit 0
}
Build-Block
Set-Content -Encoding ASCII (Join-Path $B "ready.$Name") $PID
$host.UI.RawUI.WindowTitle = "bench $Name"
while ($true) {
    $go = Join-Path $B "go.$Name"
    if (Test-Path $go) {
        $cmd = (Get-Content $go -Raw).Trim().Split(' ')
        Remove-Item $go
        Run-Workload $cmd[0] ([double]$cmd[1])
        Set-Content -Encoding ASCII (Join-Path $B "done.$Name") ("{0} {1:R}" -f $script:bytes, $script:loop)
    } elseif (Test-Path (Join-Path $B "quit.$Name")) { break }
    else { [Threading.Thread]::Sleep(5) }
}
'@
[IO.File]::WriteAllText((Join-Path $work 'shell.ps1'), $shell, $utf8)
$shellPath = Join-Path $work 'shell.ps1'

# --- the backup, taken before anything is changed ----------------------------------------------

# The backup, before the first change; the marker goes in last (if it exists the backup is complete).
# A config in bench state is never backed up; the existing backup and the last clean copy stay as they are.
if (Test-BenchState) { [Console]::Error.WriteLine('draw-bench-win: the Termurion config is in bench state; not backing it up'); exit 2 }
if (Test-Path -LiteralPath $backup) { Remove-Item -LiteralPath $backup -Recurse -Force }
New-Item -ItemType Directory -Force -Path $saved | Out-Null
foreach ($f in $files) {
    $p = Join-Path $tcfg $f
    if (Test-Path -LiteralPath $p) { Copy-Item -LiteralPath $p (Join-Path $saved $f) -ErrorAction Stop }
    else { New-Item -ItemType File -Force -Path (Join-Path $saved $f) | Out-Null; New-Item -ItemType File -Force -Path (Join-Path $saved "$f.absent") | Out-Null }
}
Keep-Clean
"bench started $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss zzz') pid $PID start $(Start-Of (Get-Process -Id $PID))" | Set-Content -Encoding ASCII $marker
function Quit-Ours {
    # Only what this bench (or the killed one before it) started, by pid and start time.
    Stop-Tracked
    Start-Sleep 1
    Get-ChildItem (Join-Path $work '*') -Include 'ready.*', 'start.*', 'go.*', 'done.*', 'quit.*' -ErrorAction SilentlyContinue | Remove-Item -Force -ErrorAction SilentlyContinue
}
function Restore-Settings {
    Quit-Ours
    if (Restore-Backup) { [Console]::Error.WriteLine('draw-bench-win: settings restored') }
    else { [Console]::Error.WriteLine("draw-bench-win: RESTORE FAILED; the backup stays in $backup and the next start retries") }
}

# --- measuring -----------------------------------------------------------------------------

Add-Type -Namespace Bench -Name Win -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("user32.dll")] public static extern System.IntPtr GetForegroundWindow();
[System.Runtime.InteropServices.DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(System.IntPtr h, out uint pid);
[System.Runtime.InteropServices.DllImport("user32.dll")] public static extern bool AllowSetForegroundWindow(int pid);
[System.Runtime.InteropServices.DllImport("user32.dll")] public static extern bool SetForegroundWindow(System.IntPtr h);
[System.Runtime.InteropServices.DllImport("user32.dll")] public static extern bool BringWindowToTop(System.IntPtr h);
[System.Runtime.InteropServices.DllImport("user32.dll")] public static extern bool ShowWindow(System.IntPtr h, int cmd);
[System.Runtime.InteropServices.DllImport("user32.dll")] public static extern bool IsWindowVisible(System.IntPtr h);
[System.Runtime.InteropServices.DllImport("user32.dll")] public static extern bool IsIconic(System.IntPtr h);
[System.Runtime.InteropServices.DllImport("user32.dll")] public static extern bool AttachThreadInput(uint from, uint to, bool attach);
[System.Runtime.InteropServices.DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
[System.Runtime.InteropServices.DllImport("kernel32.dll")] public static extern System.IntPtr GetConsoleWindow();
[System.Runtime.InteropServices.DllImport("kernel32.dll")] static extern System.IntPtr OpenProcess(uint access, bool inherit, uint pid);
[System.Runtime.InteropServices.DllImport("kernel32.dll")] static extern bool CloseHandle(System.IntPtr h);
[System.Runtime.InteropServices.DllImport("kernel32.dll")] static extern bool QueryProcessCycleTime(System.IntPtr h, out ulong cycles);
// Cycles a process has used (0 when it cannot be opened or has gone).
public static ulong Cycles(int pid) {
    System.IntPtr h = OpenProcess(0x1000, false, (uint)pid);
    if (h == System.IntPtr.Zero) return 0;
    ulong c; if (!QueryProcessCycleTime(h, out c)) c = 0;
    CloseHandle(h); return c;
}
// Cycles per second of this machine's counter, measured on this process over 300 ms.
public static double Hz() {
    System.IntPtr me = System.Diagnostics.Process.GetCurrentProcess().Handle;
    ulong a, b; var sw = System.Diagnostics.Stopwatch.StartNew();
    QueryProcessCycleTime(me, out a); while (sw.ElapsedMilliseconds < 300) {} QueryProcessCycleTime(me, out b);
    return (b - a) / sw.Elapsed.TotalSeconds;
}
public delegate bool EnumProc(System.IntPtr h, System.IntPtr l);
[System.Runtime.InteropServices.DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc f, System.IntPtr l);
// The first visible top-level window of any of the pids.
public static System.IntPtr FindWindow(int[] pids) {
    System.IntPtr best = System.IntPtr.Zero;
    EnumWindows(delegate(System.IntPtr h, System.IntPtr l) {
        uint p; GetWindowThreadProcessId(h, out p);
        if (System.Array.IndexOf(pids, (int)p) >= 0 && IsWindowVisible(h)) { best = h; return false; }
        return true;
    }, System.IntPtr.Zero);
    return best;
}
// Put the window in front. Any process may take the front from this one (ASFW_ANY); when Windows still
// refuses (this process is not the foreground one), borrow the foreground thread's input for the call.
public static bool Raise(System.IntPtr h) {
    AllowSetForegroundWindow(-1);
    if (IsIconic(h)) ShowWindow(h, 9);
    BringWindowToTop(h);
    if (SetForegroundWindow(h) && GetForegroundWindow() == h) return true;
    uint fp; uint ft = GetWindowThreadProcessId(GetForegroundWindow(), out fp);
    uint me = GetCurrentThreadId();
    bool att = ft != me && AttachThreadInput(me, ft, true);
    BringWindowToTop(h); SetForegroundWindow(h);
    if (att) AttachThreadInput(me, ft, false);
    return GetForegroundWindow() == h;
}
'@
# The runner never shows a large window: its own console goes out of sight, and each config's own
# window takes the front below.
$cw = [Bench.Win]::GetConsoleWindow(); if ($cw -ne [IntPtr]::Zero) { [void][Bench.Win]::ShowWindow($cw, 0) }
# Give the config's window the front (the runner launched it, so Windows lets it), retrying while the
# window opens. Front-Name stays the judge of whether it worked.
function Bring-Front($own) {
    for ($i = 0; $i -lt 10; $i++) {
        $h = [Bench.Win]::FindWindow([int[]]@($own))
        if ($h -ne [IntPtr]::Zero -and [Bench.Win]::Raise($h)) { return $true }
        Start-Sleep -Milliseconds 300
    }
    return $false
}
# "own:<name>" when the foreground window belongs to one of the config's own processes (by pid, so the
# owner's own window of the same program never counts), else the foreground process name.
function Front-Name($own) {
    $pid2 = [uint32]0
    [void][Bench.Win]::GetWindowThreadProcessId([Bench.Win]::GetForegroundWindow(), [ref]$pid2)
    $p = Get-Process -Id $pid2 -ErrorAction SilentlyContinue
    $n = if ($p) { $p.ProcessName } else { '?' }
    if ($own -and ($own -contains [int]$pid2)) { return "own:$n" } else { return $n }
}
# pid -> CPU seconds, for the named processes or (no names) every readable one.
function Snap($names) {
    $h = @{}
    $list = if ($names) { Get-Process -Name $names -ErrorAction SilentlyContinue } else { Get-Process }
    foreach ($p in $list) { if ($script:keep -and $script:keep.ContainsKey($p.Id)) { continue }; try { $h[$p.Id] = $p.TotalProcessorTime.TotalSeconds } catch {} }
    return $h
}
# Every process of the running config, found by parentage from its own launch (the app, its session host,
# the OpenConsole its ConPTY started), refreshed on every call; the writer shell is left out, its CPU is the
# workload's, not the terminal's. Never by process name: a terminal the owner runs is never in here.
$script:roots = @(); $script:shellPid = 0; $script:dwmBase = 0.0
function Track-Roots {
    foreach ($r in $script:roots) { $p = Get-Process -Id $r -ErrorAction SilentlyContinue; if ($p) { Track-Tree $p } }
}
function Own-Ids { Track-Roots; return @(Tracked-Live | ForEach-Object { $_.Id } | Where-Object { $_ -ne $script:shellPid }) }
# pid -> CPU cycles, for the given pids (see cyc% above).
function Snap-Cycles($ids) {
    $h = @{}
    foreach ($i in $ids) { $h[[int]$i] = [double][Bench.Win]::Cycles([int]$i) }
    return $h
}
$script:tscHz = [Bench.Win]::Hz()
function Snap-Ids($ids) {
    $h = @{}
    foreach ($i in $ids) { $p = Get-Process -Id $i -ErrorAction SilentlyContinue; if ($p) { try { $h[$p.Id] = $p.TotalProcessorTime.TotalSeconds } catch {} } }
    return $h
}
# CPU of everything that is not this config, the compositor or the writer shell, in % of a core over $secs.
function Background($own, $secs) {
    $skip = @{}; foreach ($i in $own) { $skip[[int]$i] = $true }; $skip[[int]$script:shellPid] = $true
    foreach ($d in @(Get-Process -Name dwm -ErrorAction SilentlyContinue)) { $skip[$d.Id] = $true }
    $a = Snap $null; $d0 = Snap @('dwm'); $t = [DateTime]::UtcNow
    Start-Sleep -Seconds $secs
    $b = Snap $null; $d1 = Snap @('dwm')
    $script:dwmBase = 100 * (Delta $d0 $d1 $null) / (([DateTime]::UtcNow - $t).TotalSeconds)
    return 100 * (Delta $a $b $skip) / (([DateTime]::UtcNow - $t).TotalSeconds)
}
# The three processes (name pid %) that used the most CPU between two snapshots, outside $skip.
function Top-Other($a, $b, $skip, $secs) {
    $rows = foreach ($k in $b.Keys) {
        if ($skip.ContainsKey($k)) { continue }
        $old = if ($a.ContainsKey($k)) { $a[$k] } else { 0.0 }
        $pn = (Get-Process -Id $k -ErrorAction SilentlyContinue).ProcessName
        [pscustomobject]@{ n = "$pn/$k"; v = 100 * ($b[$k] - $old) / $secs }
    }
    return (@($rows | Sort-Object v -Descending | Select-Object -First 3 | ForEach-Object { '{0} {1:N0}%' -f $_.n, $_.v }) -join ', ')
}
function Delta($a, $b, $skip) {
    $d = 0.0
    foreach ($k in $b.Keys) {
        if ($skip -and $skip.ContainsKey($k)) { continue }
        $old = if ($a.ContainsKey($k)) { $a[$k] } else { 0.0 }
        $d += $b[$k] - $old
    }
    return $d
}
function Wait-Quiet {
    $said = $false; $quiet = 0
    while ($quiet -lt 2) {
        if (Get-Process -Name cargo, rustc, link, cl -ErrorAction SilentlyContinue) {
            if (-not $said) { [Console]::Error.WriteLine('draw-bench-win: the machine is busy (a build); waiting') }
            $said = $true; $quiet = 0
        } else { $quiet++ }
        Start-Sleep 15
    }
}
function Wait-File($path, $sec) {
    $t = [Diagnostics.Stopwatch]::StartNew()
    while (-not (Test-Path -LiteralPath $path)) { if ($t.Elapsed.TotalSeconds -gt $sec) { return $false }; Start-Sleep -Milliseconds 20 }
    return $true
}

function Setup-Config($cfg) {
    Quit-Ours
    # The ceiling has no window: each run starts its own program.
    if ($cfg -eq 'pty-ceiling') { return $true }
    $prog = Program-For $cfg
    $key = $cfg
    $q = '"' + $shellPath + '"'
    if ($cfg -like 'termurion*') {
        $key = 'termurion'
        $plugin = ''
        if ($cfg -eq 'termurion-fx') { $plugin = 'lightning' } elseif ($cfg -like 'termurion-fx-*') { $plugin = $cfg.Substring(13) }
        # The Default profile runs the bench shell at the bench size; -fx turns one plugin on.
        $cmd = ('powershell.exe -NoProfile -ExecutionPolicy Bypass -File ' + $q + ' termurion').Replace('\', '\\').Replace('"', '\"')
        $lines = Get-Content -LiteralPath (Join-Path $saved 'profiles.toml')
        $o = New-Object Collections.Generic.List[string]
        $inside = $false; $done = $false
        foreach ($l in $lines) {
            if ($inside -and $l -match '^(Columns|Rows|Command|"Custom Command"|"Render Plugins") = ') { continue }
            if ($l -match '^\[\[profile\]\]' -and $done) { $inside = $false }
            $o.Add($l)
            if ($l -eq 'Name = "Default"' -and -not $done) {
                $inside = $true; $done = $true
                $o.Add("Columns = $COLS"); $o.Add("Rows = $ROWS"); $o.Add('"Custom Command" = "Yes"'); $o.Add("Command = `"$cmd`"")
                if ($plugin) { $o.Add("`"Render Plugins`" = [`"$plugin`"]") }
            }
        }
        [IO.File]::WriteAllText((Join-Path $tcfg 'profiles.toml'), (($o -join "`n") + "`n"), $utf8)
        [IO.File]::WriteAllText((Join-Path $tcfg 'settings.toml'), ((Settings-Lines $cfg (Join-Path $saved 'settings.toml')) -join "`n") + "`n", $utf8)
        Remove-Item -LiteralPath (Join-Path $tcfg 'state') -Force -ErrorAction SilentlyContinue
        $started = Start-Process -FilePath $prog -PassThru; Track-Tree $started
    } elseif ($cfg -eq 'windows-terminal') {
        # A Windows Terminal started normally hands its window to the owner's running one (one process,
        # every tab's OpenConsole under it). An elevated one does not (it cannot join an unelevated one), so
        # it is a process of its own, and this bench (which Skip-Reason requires to be elevated) starts it.
        $a = "--size $COLS,$ROWS --pos $X,$Y powershell.exe -NoProfile -ExecutionPolicy Bypass -File $q windows-terminal"
        $started = Start-Process -FilePath $prog -ArgumentList $a -PassThru; Track-Tree $started
    } elseif ($cfg -eq 'wezterm') {
        $a = "--config initial_cols=$COLS --config initial_rows=$ROWS --config window_close_confirmation=\`"NeverPrompt\`" start -- powershell.exe -NoProfile -ExecutionPolicy Bypass -File $q wezterm"
        $started = Start-Process -FilePath $prog -ArgumentList $a -PassThru; Track-Tree $started
    }
    if (-not (Wait-File (Join-Path $work "ready.$key") 40)) { [Console]::Error.WriteLine("draw-bench-win: $cfg did not start its shell"); return $false }
    Start-Sleep 3
    # The session host and OpenConsole exist by now: record them too.
    if ($started) { Track-Tree $started }
    # A launcher (wt) may have handed off to a process that is not below it: find its terminal by the
    # shell it started (ready.<key> holds the shell's pid) and walk up from there, never by name alone.
    $sp = [int](Get-Content (Join-Path $work "ready.$key") -ErrorAction SilentlyContinue)
    $shellProc = if ($sp) { Get-Process -Id $sp -ErrorAction SilentlyContinue } else { $null }
    $script:roots = @(); if ($started) { $script:roots += $started.Id }
    if ($shellProc) { Track-Process $shellProc; $script:roots += (Track-Ancestors $sp) }
    $script:shellPid = $sp
    Track-Roots
    [Console]::Error.WriteLine("draw-bench-win: $cfg is up")
    return $true
}

# The ceiling run: the flood writer under pty-ceiling, which reads ConPTY and drops every byte (on the
# ConPTY beside the plain termurion build). CPU and memory are pty-ceiling's and its OpenConsole's (found by
# parentage from the launch), measured from the moment the writer's loop starts (it writes start.ceiling with
# its pid then) to the last reading before the run ends; the shell's bytes and write-loop seconds give the MB/s.
function Run-Ceiling {
    $exe = Program-For 'pty-ceiling'
    $conptyDir = Split-Path -Parent (Find-Termurion $Termurion 'Programs\Termurion')
    $oc = Join-Path $work 'ceil.out'; $dn = Join-Path $work 'done.ceiling'; $sf = Join-Path $work 'start.ceiling'
    Remove-Item $oc, $dn, $sf -Force -ErrorAction SilentlyContinue
    $script:roots = @(); $script:shellPid = 0
    $base = Background @() $BaseSecs
    $cargs = "--secs $($Secs + 30) --exe-dir `"$conptyDir`" -- powershell.exe -NoProfile -ExecutionPolicy Bypass -File `"$shellPath`" ceiling -Once flood -OnceSecs $Secs"
    $t0 = [DateTime]::UtcNow
    $p = Start-Process -FilePath $exe -ArgumentList $cargs -PassThru -WindowStyle Hidden -RedirectStandardOutput $oc
    Track-Process $p
    $script:roots = @($p.Id)
    $own = $null; $c0 = $null; $cLast = @{}; $rssLast = 0.0; $privLast = 0.0; $tBegin = $null; $tLast = $null; $a0 = $null
    while (-not $p.HasExited) {
        if (-not $own) {
            if (Test-Path -LiteralPath $sf) {
                $script:shellPid = [int]((Get-Content -LiteralPath $sf -ErrorAction SilentlyContinue) -join '').Trim()
                $own = @(Own-Ids)
                $a0 = Snap $null
                $c0 = Snap-Ids $own; $tBegin = [DateTime]::UtcNow
            }
        } else {
            $cLast = Snap-Ids $own; $tLast = [DateTime]::UtcNow
            $r = 0.0; $v = 0.0; foreach ($i in $own) { $q = Get-Process -Id $i -ErrorAction SilentlyContinue; if ($q) { $r += $q.WorkingSet64; $v += $q.PrivateMemorySize64 } }
            if ($r -gt 0) { $rssLast = $r; $privLast = $v }
        }
        Start-Sleep -Milliseconds 250
    }
    $t1 = [DateTime]::UtcNow
    $f = @((Get-Content $dn -ErrorAction SilentlyContinue) -split '\s+' | Where-Object { $_ })
    $bytes = if ($f.Count) { [double]$f[0] } else { 0.0 }
    $loopSecs = if ($f.Count -ge 2 -and [double]$f[1] -gt 0) { [double]$f[1] } else { 0.0 }
    $wall = ($t1 - $t0).TotalSeconds
    $cpu = 0.0; $other = 0.0; $top = ''
    if ($own -and $tLast) {
        $span = ($tLast - $tBegin).TotalSeconds
        foreach ($k in $cLast.Keys) { $cpu += $cLast[$k] - $(if ($c0.ContainsKey($k)) { $c0[$k] } else { 0.0 }) }
        $cpu = 100 * $cpu / $span
        $a1 = Snap $null
        $skip = @{}; foreach ($i in $own) { $skip[[int]$i] = $true }; $skip[[int]$script:shellPid] = $true
        foreach ($d in @(Get-Process -Name dwm -ErrorAction SilentlyContinue)) { $skip[$d.Id] = $true }
        $other = 100 * (Delta $a0 $a1 $skip) / (([DateTime]::UtcNow - $tBegin).TotalSeconds)
        $top = Top-Other $a0 $a1 $skip (([DateTime]::UtcNow - $tBegin).TotalSeconds)
    }
    if (Test-Path $oc) { Get-Content $oc | Add-Content -Encoding ASCII (Join-Path $Out 'ceiling.txt') }
    return @(('{0:N2}' -f $wall), ('{0:N1}' -f $cpu), '0.0', '-', ('{0:N2}' -f ($bytes / $(if ($loopSecs -gt 0) { $loopSecs } else { $wall }) / 1e6)), ('{0:N1}' -f $other), 'yes', ('{0:N0}' -f ($rssLast / 1MB)), ('{0:N1}' -f $base), $top, '-', '-', ('{0:N0}' -f ($privLast / 1MB)))
}

# One measured run: returns the fields wall, cpu, ws, fps, mb, other, front, rss.
function Run-One($cfg, $wl) {
    if ($cfg -eq 'pty-ceiling') { return Run-Ceiling }
    $key = if ($cfg -like 'termurion*') { 'termurion' } else { $cfg }
    $exeName = if ($cfg -like 'termurion*') { 'termurion' } elseif ($cfg -eq 'windows-terminal') { 'WindowsTerminal' } else { 'wezterm-gui' }
    $shellPid = [int](Get-Content (Join-Path $work "ready.$key"))
    $own = Own-Ids
    # What the machine was doing around the run before it starts, so a steady load does not count as noise.
    $base = Background $own $BaseSecs
    $own = Own-Ids
    [void](Bring-Front $own)
    $f0 = Front-Name $own
    $a0 = Snap $null; $tAll0 = [DateTime]::UtcNow
    Remove-Item (Join-Path $work "done.$key") -Force -ErrorAction SilentlyContinue
    $pm = $null; $pmFile = Join-Path $work 'present.csv'
    if ($presentMonExe) {
        Remove-Item $pmFile -Force -ErrorAction SilentlyContinue
        $pm = Start-Process -FilePath $presentMonExe -ArgumentList "--process_name $exeName.exe --timed $Secs --terminate_after_timed --output_file `"$pmFile`" --stop_existing_session" -PassThru -WindowStyle Hidden
        Start-Sleep -Milliseconds 800
    }
    $c0 = Snap-Ids $own; $y0 = Snap-Cycles $own; $w0 = Snap @('dwm'); $t0 = [DateTime]::UtcNow
    Set-Content -Encoding ASCII (Join-Path $work "go.$key") "$wl $Secs"
    [void](Wait-File (Join-Path $work "done.$key") ($Secs + 30))
    $own = Own-Ids
    $c1 = Snap-Ids $own; $y1 = Snap-Cycles $own; $w1 = Snap @('dwm'); $t1 = [DateTime]::UtcNow
    $rss = 0.0; $priv = 0.0
    foreach ($i in $own) { $p = Get-Process -Id $i -ErrorAction SilentlyContinue; if ($p) { $rss += $p.WorkingSet64; $priv += $p.PrivateMemorySize64 } }
    # done.<key> is "<bytes> <seconds of the write loop>"; with no seconds, the wall time stands in.
    $dn = @((Get-Content (Join-Path $work "done.$key") -ErrorAction SilentlyContinue) -split '\s+' | Where-Object { $_ })
    $bytes = if ($dn.Count) { [double]$dn[0] } else { 0.0 }
    $loopSecs = if ($dn.Count -ge 2 -and [double]$dn[1] -gt 0) { [double]$dn[1] } else { 0.0 }
    $a1 = Snap $null; $tAll1 = [DateTime]::UtcNow
    $f1 = Front-Name $own
    $fps = '-'
    if ($pm) {
        [void]$pm.WaitForExit(15000)
        if (Test-Path $pmFile) { $fps = '{0:N1}' -f (([IO.File]::ReadAllLines($pmFile).Count - 1) / $Secs) }
    }
    $wall = ($t1 - $t0).TotalSeconds
    $cpu = 100 * (Delta $c0 $c1 $null) / $wall
    $cyc = 100 * (Delta $y0 $y1 $null) / $script:tscHz / $wall
    $ws = 100 * (Delta $w0 $w1 $null) / $wall
    # Everything that is not the terminal, the compositor or the writer shell is noise.
    $skip = @{}
    foreach ($k in $c1.Keys) { $skip[$k] = $true }
    foreach ($k in $w1.Keys) { $skip[$k] = $true }
    $skip[$shellPid] = $true
    $other = 100 * (Delta $a0 $a1 $skip) / (($tAll1 - $tAll0).TotalSeconds)
    $top = Top-Other $a0 $a1 $skip (($tAll1 - $tAll0).TotalSeconds)
    $dwmNet = $ws - $script:dwmBase
    $front = if ($f0 -like 'own:*' -and $f1 -like 'own:*') { 'yes' } else { "no($f0/$f1)" }
    return @(('{0:N2}' -f $wall), ('{0:N1}' -f $cpu), ('{0:N1}' -f $ws), $fps, ('{0:N2}' -f ($bytes / $(if ($loopSecs -gt 0) { $loopSecs } else { $wall }) / 1e6)), ('{0:N1}' -f $other), $front, ('{0:N0}' -f ($rss / 1MB)), ('{0:N1}' -f $base), $top, ('{0:N1}' -f $dwmNet), ('{0:N2}' -f $cyc), ('{0:N0}' -f ($priv / 1MB)))
}

function Med($v) {
    $s = @($v | ForEach-Object { [double]$_ } | Sort-Object)
    $n = $s.Count
    if ($n -eq 0) { return 0 }
    if ($n % 2) { return $s[($n - 1) / 2] } else { return ($s[$n / 2 - 1] + $s[$n / 2]) / 2 }
}

try {
    for ($pass = 1; $pass -le $Passes; $pass++) {
        foreach ($cfg in $Config) {
            $r = Skip-Reason $cfg
            if ($r) { [Console]::Error.WriteLine("draw-bench-win: skipping ${cfg}: $r"); continue }
            Wait-Quiet
            if (-not (Setup-Config $cfg)) { continue }
            foreach ($wl in (Workloads-For $cfg)) {
                $note = ''
                for ($try = 1; $try -le 8; $try++) {
                    Wait-Quiet
                    $f = Run-One $cfg $wl
                    if ($f[6] -eq 'yes' -and ([double]$f[5] - [double]$f[8]) -lt $NoisePct) { break }
                    [Console]::Error.WriteLine("draw-bench-win: $cfg $wl try ${try}: front $($f[6]), other processes $($f[5])% of a core against $($f[8])% before; again (top: $($f[9]))")
                    if ($try -eq 8) { $note = 'noisy' }
                }
                (@($cfg, $wl, $pass) + $f[0..6] + @($(if ($note) { $note } else { "bg $($f[8])%; top $($f[9])" }), $f[7], $f[10], $f[11], $f[12])) -join "`t" | Add-Content -Encoding ASCII $results
                [Console]::Error.WriteLine(('{0,-13} {1,-9} pass {2}: cpu {3}%  cyc {11}%  ws {4}%  dwm-net {10}%  fps {5}  {6} MB/s  other {7}% (before {9}%)  front {8}' -f $cfg, $wl, $pass, $f[1], $f[2], $f[3], $f[4], $f[5], $f[6], $f[8], $f[10], $f[11]))
            }
        }
    }
    # The table: the median over passes of each config and workload (same layout as draw-bench).
    $rows = @(Import-Csv -Delimiter "`t" $results)
    $tbl = New-Object Collections.Generic.List[string]
    $tbl.Add('| config | workload | CPU % | CPU % by cycles | WindowServer % | dwm net % | frames/s | MB/s | RSS MB | Private MB |')
    $tbl.Add('|---|---|---|---|---|---|---|---|---|---|')
    $seen = @{}
    foreach ($r in $rows) {
        $k = $r.config + "`t" + $r.workload
        if ($seen.ContainsKey($k)) { continue }
        $seen[$k] = $true
        $g = @($rows | Where-Object { $_.config -eq $r.config -and $_.workload -eq $r.workload })
        $fpsv = @($g | ForEach-Object { $_.fps } | Where-Object { $_ -ne '-' })
        $fpsText = if ($fpsv.Count) { '{0:N1}' -f (Med $fpsv) } else { '-' }
        $dv = @($g | ForEach-Object { $_.dwm_net_pct } | Where-Object { $_ -and $_ -ne '-' })
        $dwmText = if ($dv.Count) { '{0:N1}' -f (Med $dv) } else { '-' }
        $cv = @($g | ForEach-Object { $_.cpu_cyc_pct } | Where-Object { $_ -and $_ -ne '-' })
        $cycText = if ($cv.Count) { '{0:N2}' -f (Med $cv) } else { '-' }
        $pv = @($g | ForEach-Object { $_.priv_mb } | Where-Object { $_ })
        $privText = if ($pv.Count) { '{0:N0}' -f (Med $pv) } else { '-' }
        $tbl.Add(('| {0} | {1} | {2:N1} | {8} | {3:N1} | {7} | {4} | {5:N2} | {6:N0} | {9} |' -f $r.config, $r.workload, (Med ($g | ForEach-Object { $_.cpu_pct })), (Med ($g | ForEach-Object { $_.ws_pct })), $fpsText, (Med ($g | ForEach-Object { $_.mb_s })), (Med ($g | ForEach-Object { $_.rss_mb })), $dwmText, $cycText, $privText))
    }
    Write-Output ''
    $tbl | Tee-Object -FilePath (Join-Path $Out 'table.md')
    [Console]::Error.WriteLine("draw-bench-win: results in $Out")
} finally {
    Restore-Settings
}
