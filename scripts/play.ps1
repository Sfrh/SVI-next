# Starts the title with the settings this fork is played with (README.md, "Getting started").
#   scripts\play.ps1 -Exe <path of your own copy's executable>
# -Safe         without the newer, faster ways (the first thing to try when something is wrong)
# -RayTracing   the title's own ray-traced indirect light: lit interiors, about a third slower
# -Windowed     a window instead of the whole screen (full screen is the default)
# -NoPanel      without the performance panel (on by default, F3 hides it while playing)
# -SkipShaders  start even when the shader cache is cold (otherwise every shader is translated first)
# -WarmPipelines  before launch, warm pipelines used in previous runs
# -Console      series-x (the default) or series-s: the console the title takes this PC for
# -FrameGen     AMD frame generation
# -Fsr / -Dlss  PC upscaling in Series S (quality, balanced or performance)
# -Fsr4K        PC FidelityFX at 3840x2160 (quality, balanced or performance)
# -Dlss4K       NVIDIA DLSS at 3840x2160 (quality, balanced or performance); FSR if it cannot start
# -FrameIntervalMs  use a frame interval in milliseconds (0 removes the limit)
# -Build        target\diag (the default, the build all measurements are of) or target\release
# -Machine      auto (the default: by GPU vendor; on NVIDIA, worker counts sized to the CPU and,
#               for a card of 10 to 19 GB, title buffers in the card's memory),
#               7900xtx, 4070, 4070tisuper, 4090, 3060 or laptop
#               (3060: a six-core NVIDIA desktop with 16 GB of RAM and a 12 GB card, docs/rtx3060-16gb.md;
#               laptop: an NVIDIA PC with 16 GB of RAM and a 6-8 GB card, docs/laptop-16gb.md)
# -Hooks        the memory hooks (SVI_GPU_ONLY=1, SVI_KNOWN_WRITES=1), off by default
# -More         other settings: -More @{SVI_PANEL='1'} or -More @{SVI_AMBIENT='1.0'}
# On a smaller NVIDIA PC, compare the same Series S scene after a fresh start
# with one override at a time, e.g. -More @{SVI_LAND_THREADS='3'} for
# copy-back work, or -More @{SVI_THIN_THREADS='6'} for list translation.
# Run it from a normal window, not as administrator: the driver then keeps its shader cache elsewhere.
param(
    [Parameter(Mandatory)][string]$Exe,
    [switch]$Safe,
    [switch]$RayTracing,
    [switch]$Windowed,
    [switch]$NoPanel,
    [switch]$SkipShaders,
    [switch]$WarmPipelines,
    [ValidateSet('series-x', 'series-s')][string]$Console = 'series-x',
    [switch]$FrameGen,
    [switch]$Hooks,
    [ValidateSet('quality', 'balanced', 'performance')][string]$Fsr,
    [ValidateSet('quality', 'balanced', 'performance')][string]$Dlss,
    [ValidateSet('quality', 'balanced', 'performance')][string]$Fsr4K,
    [ValidateSet('quality', 'balanced', 'performance')][string]$Dlss4K,
    [ValidateRange(0.0, 1000.0)][double]$FrameIntervalMs,
    [ValidateSet('diag', 'release')][string]$Build = 'diag',
    [ValidateSet('auto', '7900xtx', '4070', '4070tisuper', '4090', '3060', 'laptop')][string]$Machine = 'auto',
    [hashtable]$More = @{},
    # NVIDIA Nsight Graphics GPU Trace: options for `ngfx --activity "GPU Trace Profiler"`
    # (e.g. '--start-after-ms 150000 --limit-to-frames 3 --auto-export --output-dir E:	race').
    [string]$GpuTrace = ''
)
$settings = @{
    SVI_TEXTURE_NO_WAIT = '1'; SVI_RELAY = '2'; SVI_WIDE_BACK = '1'; SVI_CARD_REHASH_RUNS = '1'
    SVI_JOIN_COPIES = '1'; SVI_INDIRECT_WINDOW = '1'; SVI_RELAY_COPY = '1'; SVI_CARD_STEPS = '2'
    SVI_TITLE_PRIORITIES = '0'
    SVI_SHOW_AFTER = '1'; SVI_AMBIENT = '0.8'; SVI_D3D12_DRED = 'faults'
    # SVI-next: table entries done earlier in a list are not done again (table memo: list translation 213 -> 115 ms
    # of CPU a frame). Renderer port 2 (SVI_PORT_DESCRIPTORS=1, heap sync 22 -> 16 ms a frame) stays off: the
    # title writes view records through stores it does not patch (copies in system DLLs too), and those slots showed
    # stale textures (2026-11-27, prison corridor and diner cutscenes: decals that grow and shrink, wrong faces).
    SVI_TABLE_MEMO = '1'
    # Two frames may be sent ahead (prison room 2026-11-26: the title's wait at its present 24 -> 0 ms).
    SVI_SUBMIT_FRAMES = '2'
}
$ram = (Get-CimInstance Win32_ComputerSystem -ErrorAction SilentlyContinue).TotalPhysicalMemory
$controllers = @(if ($Machine -in 'auto', '7900xtx') {
    Get-CimInstance Win32_VideoController -ErrorAction SilentlyContinue
})
$nvidiaControllers = @($controllers | Where-Object { $_.PNPDeviceID -match 'VEN_10DE' })
$hasNvidia = $nvidiaControllers.Count -gt 0
$autoNvidia = $Machine -eq 'auto' -and $hasNvidia
$cardGb = 0
$autoAdds = @{}
if ($Machine -eq 'auto') {
    # Keep the vendor defaults for rendering. The measured machine profiles are explicit.
    $Machine = if ($hasNvidia) { '4090' } else { '7900xtx' }
    # Read the driver key for the detected NVIDIA adapter. Old driver entries and
    # ambiguous adapter selections must not determine the automatic memory profile.
    if ($autoNvidia -and -not $Safe -and $nvidiaControllers.Count -eq 1 -and
        -not $More.ContainsKey('SVI_D3D12_ADAPTER') -and
        (Get-Command Get-PnpDeviceProperty -ErrorAction SilentlyContinue)) {
        $driverKey = (Get-PnpDeviceProperty -InstanceId $nvidiaControllers[0].PNPDeviceID -KeyName 'DEVPKEY_Device_Driver' -ErrorAction SilentlyContinue).Data
        if ($driverKey -match '^\{4d36e968-e325-11ce-bfc1-08002be10318\}\\\d+$') {
            $entry = Get-ItemProperty -LiteralPath "HKLM:\SYSTEM\CurrentControlSet\Control\Class\$driverKey" -Name 'HardwareInformation.qwMemorySize' -ErrorAction SilentlyContinue
            $cardBytes = $entry.'HardwareInformation.qwMemorySize' -as [uint64]
            $cardGb = [int][math]::Round($cardBytes / 1GB)
        }
    }
}

# What -Machine auto adds to the NVIDIA defaults for a card of $CardGb GB and a CPU of $Cores cores.
# - 10 to 19 GB: the memory settings of -Machine 4070 (and, from 15 GB, of -Machine 4070tisuper).
#   Under a 20 GiB budget the defaults leave title buffers under 4 MiB in the PC's memory, where
#   every access a shader makes crosses the bus: 16 fps against 29 on an RTX 5080
#   (docs/rtx5080-16gb.md), 7.4 against 14.7 on an RTX 3080 10 GB (docs/rtx4070-performance.md).
#   Not under -Safe, as in those presets. Smaller cards keep the defaults: the laptop preset
#   that fits them trades other things (docs/laptop-16gb.md).
# - Up to eight cores: those presets' three pipeline workers. The default ten, next to the
#   page-mapping threads, left 125 pipelines unmade at the start of the world on eight cores.
function Get-AutoNvidiaSettings([int]$CardGb, [int]$Cores, [bool]$Safe) {
    $adds = [ordered]@{}
    if ($Cores -le 8) { $adds.SVI_PIPELINE_WORKERS = '3' }
    if (-not $Safe -and $CardGb -ge 10 -and $CardGb -lt 20) {
        $adds.SVI_CARD_RESERVE_BUDGETS = '1'
        $adds.SVI_CARD_BUFFERS_MIN_KB = '64'; $adds.SVI_CARD_BUFFERS_MB = '1536'
        $adds.SVI_CARD_WINDOWS_MB = '1024'
        if ($CardGb -ge 15) { $adds.SVI_WINDOWS_BAR_MB = '4096' }
    }
    $adds
}
if ($Machine -eq '7900xtx') {
    # i9-12900K, RX 7900 XTX, 64 GB: the page-mapping lock was fastest with one
    # thread, and the AMD driver lowers its clocks between submissions.
    $settings.SVI_MAP_THREADS = '1'; $settings.SVI_CARD_AWAKE = '1'

    # Issue #138: these driver and adapter combinations can reset at world load.
    if (-not $hasNvidia -and -not $More.ContainsKey('SVI_RELAY')) {
        $os = Get-CimInstance Win32_OperatingSystem -ErrorAction SilentlyContinue
        if (($os.BuildNumber -as [int]) -ge 22000) {
            $ltsc = $os.Caption -match '\bLTSC\b'
            $affected = $controllers | Where-Object {
                $_.PNPDeviceID -match 'VEN_1002' -and (
                    ($ltsc -and $_.Name -match '\bRX\s+6700\s+XT\b' -and
                        $_.DriverVersion -in '32.0.21045.26001', '32.0.32029.2010') -or
                    ($_.Name -match '\bRX\s+6900\s+XT\b' -and $_.DriverVersion -eq '32.0.21045.29003')
                )
            } | Select-Object -First 1
            if ($affected) {
                $settings.SVI_RELAY = '0'
                Write-Host "Using relay mode 0 for $($affected.Name) on $($os.Caption) (driver $($affected.DriverVersion), issue #138)."
            }
        }
    }
} else {
    # RTX 4090, Ryzen 9 9950X3D (16 cores of one kind, two caches), 48 GB.
    # NVIDIA sets its clocks by the driver's power mode: no spinner on the compute queue.
    $record, $update, $land = 12, 8, 6
    if ($autoNvidia -or $Machine -eq 'laptop') {
        $coreCount = (Get-CimInstance Win32_Processor -ErrorAction SilentlyContinue |
            Measure-Object -Property NumberOfCores -Sum).Sum
        if (-not $coreCount) {
            # The physical topology is unknown. Use the smaller desktop defaults.
            $coreCount = [math]::Min(8, [Environment]::ProcessorCount)
        }
        $coreCount = [math]::Min($coreCount, [Environment]::ProcessorCount)
        if ($coreCount -le 6) {
            $record, $update, $land = $coreCount, [math]::Min(4, $coreCount), [math]::Min(3, $coreCount)
        } elseif ($coreCount -lt 16) {
            $record, $update, $land = [math]::Min(8, $coreCount), 6, 4
        }
    }
    $settings.SVI_THIN_THREADS = [string]$record
    $settings.SVI_UNDER_THREADS = [string]$update
    $settings.SVI_LAND_THREADS = [string]$land
    if (-not $Safe) {
        # Pages are mapped by several threads only while the title streams
        # (not the default: one run behind it).
        $settings.SVI_MAP_THREADS = 'auto'
        # A fill of the constant-buffer ring that a small copy at its place writes
        # into refused the whole submission to the card steps; in list order it is
        # taken (submit thread 104.7 -> 50.9 ms a frame, 12.1 -> 14.3 fps here).
        $settings.SVI_PLACED_ORDER = '1'
    }
    if ($autoNvidia -or $Machine -eq 'laptop') {
        $autoAdds = Get-AutoNvidiaSettings $cardGb $coreCount ([bool]$Safe)
        foreach ($k in $autoAdds.Keys) { $settings[$k] = $autoAdds[$k] }
    }
}
if ($Machine -in '4070', '3060') {
    # Ryzen 7 7800X3D: eight physical cores, versus the 4090 test PC's sixteen.
    # Keep the same rendering profile; spend VRAM on
    # shader buffers before textures consume it. No approximate shader modes.
    $settings.SVI_THIN_THREADS = '8'; $settings.SVI_UNDER_THREADS = '6'; $settings.SVI_LAND_THREADS = '4'
    $settings.SVI_MAP_THREADS = '1'; $settings.SVI_PIPELINE_WORKERS = '3'
    if (-not $Safe) {
        $settings.SVI_CARD_RESERVE_BUDGETS = '1'
        $settings.SVI_CARD_BUFFERS_MIN_KB = '64'; $settings.SVI_CARD_BUFFERS_MB = '1536'
        $settings.SVI_CARD_WINDOWS_MB = '1024'
    }
}
if ($Machine -eq '3060') {
    # i5-12400F (six cores, twelve threads), RTX 3060 12 GB, 16 GB (docs/rtx3060-16gb.md); asked for
    # explicitly, the measurements cover that one machine. The 4070 settings above, with fewer
    # threads for six cores, pages mapped by several threads while the title streams, and up to
    # 3 GB of windows in the card's memory (Resizable BAR) instead of the RAM 16 GB doesn't have.
    $settings.SVI_THIN_THREADS = '6'; $settings.SVI_UNDER_THREADS = '4'; $settings.SVI_LAND_THREADS = '3'
    $settings.SVI_WINDOWS_BAR_MB = '3072'
    if (-not $Safe) { $settings.SVI_MAP_THREADS = 'auto' }
}
if ($Machine -eq '4070tisuper') {
    # RTX 4070 Ti SUPER (16 GB, DXGI budget about 15.3 GB), Ryzen 7 9850X3D (eight cores), 32 GB.
    # The 4070 profile's threads and card budgets: doubling them (3 GB of buffer copies, 4 GB of
    # windows) took the card from 6.8 to 9.3 GB in the prison walk with the same frames (median
    # 30, p10 27.5) and 2.5 GB more private memory, since a card copy keeps its CPU side in RAM.
    # What the 16 GB card can take instead is the windows themselves, with no CPU side:
    # up to 4 GB of them in card memory the CPU maps. That needs Resizable BAR (the GPU upload
    # heap); without it the setting does nothing and windows stay as on the 4070 profile.
    $settings.SVI_THIN_THREADS = '8'; $settings.SVI_UNDER_THREADS = '6'; $settings.SVI_LAND_THREADS = '4'
    $settings.SVI_MAP_THREADS = '1'; $settings.SVI_PIPELINE_WORKERS = '3'
    if (-not $Safe) {
        $settings.SVI_CARD_RESERVE_BUDGETS = '1'
        $settings.SVI_CARD_BUFFERS_MIN_KB = '64'; $settings.SVI_CARD_BUFFERS_MB = '1536'
        $settings.SVI_CARD_WINDOWS_MB = '1024'; $settings.SVI_WINDOWS_BAR_MB = '4096'
    }
}
if ($Machine -eq 'laptop') {
    # i7-13700H, RTX 3050 6 GB Laptop GPU, 16 GB (docs/laptop-16gb.md); asked for explicitly,
    # the measurements cover that one machine. On top of the NVIDIA settings above,
    # what makes the world load fit in 16 GB. These stay under -Safe too,
    # since without them the world load runs out of RAM.
    # Game files read past Windows' file cache, title buffers in its private memory used in
    # place, windows outside buffers cut on 64 KiB with their tails, and up to 3 GB of them in
    # the card's memory (Resizable BAR) instead of RAM. The card's own copies of title buffers
    # get 256 MB, which leaves the card room for those windows.
    $settings.SVI_DSTORAGE_IO = 'direct'; $settings.SVI_INPLACE = '2'
    $settings.SVI_WINDOW_KB = '64'; $settings.SVI_WINDOW_TAILS = '1'
    $settings.SVI_WINDOWS_BAR_MB = '3072'; $settings.SVI_CARD_BUFFERS_MB = '256'
    $settings.SVI_LEVELS_ON_DEMAND = '1'
    # A ceiling on the game's working set: past it Windows trims the game's own pages, not the
    # rest of the PC's (16 GB: 4,500 MB, which leaves about 11.6 GB for Windows, the memory the
    # card shares and the desktop; with no ceiling free RAM ran out before the world loaded).
    if ($ram) {
        $settings.SVI_WORKING_SET_MB = [string][math]::Max(3072, [int64]($ram / 1MB) - 11624)
    }
    # A 1080p output drawn at half size by the title's own upscaler: the card stays at about
    # 4.2 GB of a 5.2 GB budget.
    $settings.SVI_OUTPUT = '1920x1080'; $settings.SVI_UPSCALER = '6'; $settings.SVI_RENDER_SCALE = '0.5'
    # No RAM throttle and no change to the title's watchdog here: the world load fits with the
    # settings above (docs/laptop-16gb.md); for longer sessions see #96 and #126 there.
}
# -Safe leaves out every way still on trial, and the newest faster ones.
if ($Safe) {
    $settings.SVI_UNDER_WIDE = '0'; $settings.SVI_LAND_ECHO = '0'
} else {
    $settings.SVI_THIN = '1'; $settings.SVI_JOIN_PARTS = '8'; $settings.SVI_UPLOAD_AHEAD = '1'
    # A dispatch does not end a batch of argument clamps before the title waits
    # for it: off by default, as other ways the title may wait are not known.
    $settings.SVI_INDIRECT_BATCH = '2'
}
if ($RayTracing) { $settings.SVI_BVH_BUILDER = '1' }
# The whole screen, with no frame, as on the console.
if (-not $Windowed) { $settings.SVI_FULLSCREEN = '1' }
# The performance panel (FPS, frame times, GPU, CPU, VRAM, RAM) in the upper left
# corner, so clips and screenshots show what the build runs at and on what PC.
if (-not $NoPanel) { $settings.SVI_PANEL = '1' }
if ($FrameGen) { $settings.SVI_FRAMEGEN = '1' }
# Memory hooks (after Op-lite/victory-scarlett): GPU-only pages not watched; SVI_KNOWN_WRITES is not read by SVI-next yet.
if ($Hooks) { $settings.SVI_GPU_ONLY = '1'; $settings.SVI_KNOWN_WRITES = '1' }
if ($Fsr -or $Dlss) {
    $settings.Remove('SVI_UPSCALER')
    $settings.Remove('SVI_RENDER_SCALE')
}
if ($Fsr) { $settings.SVI_FSR = $Fsr.ToLowerInvariant() }
if ($Dlss) { $settings.SVI_DLSS = $Dlss.ToLowerInvariant() }
if ($Fsr4K) { $settings.SVI_FSR_4K = $Fsr4K.ToLowerInvariant() }
if ($Dlss4K) { $settings.SVI_DLSS_4K = $Dlss4K.ToLowerInvariant() }
if ($PSBoundParameters.ContainsKey('FrameIntervalMs')) {
    $settings.SVI_FRAME_INTERVAL_MS = $FrameIntervalMs.ToString([Globalization.CultureInfo]::InvariantCulture)
}
foreach ($k in $More.Keys) { $settings[$k] = $More[$k] }

$profile = if ($autoNvidia) { 'automatic NVIDIA profile' } else { $Machine }
Write-Host "Settings for the $profile$(if ($Safe) { ', safe' })$(if ($RayTracing) { ', with ray tracing' })."
if ($autoAdds.Contains('SVI_CARD_BUFFERS_MIN_KB')) {
    $preset = if ($cardGb -ge 15) { '4070tisuper' } else { '4070' }
    Write-Host ("This NVIDIA card has $cardGb GB: title buffers go to the card's memory, with the memory settings of " +
        "-Machine $preset (docs/rtx5080-16gb.md). -Machine 4090 keeps the buffers under 4 MiB in the PC's memory.")
}
if ($Console -eq 'series-s' -and $Machine -ne '7900xtx') {
    Write-Host ("Series S requests {0} list translation threads, {1} for memory updates, and {2} for landing." -f
        $settings.SVI_THIN_THREADS, $settings.SVI_UNDER_THREADS, $settings.SVI_LAND_THREADS)
}
if ($ram -and $ram -lt 60GB) {
    Write-Host ("Windows reports {0:N1} GiB of physical RAM. Keep a system-managed page file. See docs/measurements.md for measured Series S memory use." -f ($ram / 1GB))
}

$svi = Join-Path $PSScriptRoot "..\target\$Build\svi.exe"
if (-not (Test-Path -LiteralPath $svi -PathType Leaf)) { Write-Host "No $svi. Build it first (README.md)."; exit 1 }
if (-not (Test-Path -LiteralPath $Exe -PathType Leaf)) { Write-Host "No $Exe."; exit 1 }
$svi = (Resolve-Path -LiteralPath $svi).Path
Write-Host "SVI executable $svi"
try {
    $checksum = Get-FileHash -LiteralPath $svi -Algorithm SHA256 -ErrorAction Stop
    Write-Host "Vice-Tay SHA-256 $($checksum.Hash)"
} catch {
    Write-Warning "Could not read the Vice-Tay executable checksum: $($_.Exception.Message)"
}
# (Other settings left over in this window go; where your files are stays.)
$paths = 'SVI_CONFIG', 'SVI_GAME_DIR', 'SVI_CACHE_DIR', 'SVI_DATA_DIR', 'SVI_FIDELITYFX_DIR', 'SVI_FFX_FG_DIR', 'SVI_DLSS_DIR'
$inherited = @(Get-ChildItem Env:SVI_* | Where-Object { $_.Name -notin $paths })
foreach ($entry in $inherited) { Remove-Item "Env:$($entry.Name)" }
foreach ($k in $settings.Keys) { Set-Item "Env:$k" $settings[$k] }
$discarded = $inherited | Where-Object {
    $_.Name -notin $More.Keys -and -not $_.Value.Equals([Environment]::GetEnvironmentVariable($_.Name))
} | Sort-Object Name
if ($discarded) {
    Write-Host "Discarded inherited values for $($discarded.Name -join ', '). Use -More to pass them explicitly."
}
$Exe = (Resolve-Path -LiteralPath $Exe).Path
Push-Location (Join-Path $PSScriptRoot '..')   # svi.toml is looked for here
try {
    if (-not $SkipShaders) {
        $config = & $svi config
        if ($LASTEXITCODE -eq 0) {
            $cache = $config | Select-String '^cache_dir\s*:\s*(.+)$' | Select-Object -First 1
            if ($cache) {
                $source = Split-Path -LiteralPath $Exe
                $game = $config | Select-String '^game_dir\s*:\s*(.+)$' | Select-Object -First 1
                if ($game -and (Test-Path -LiteralPath $game.Matches[0].Groups[1].Value -PathType Container)) {
                    $source = $game.Matches[0].Groups[1].Value
                }
                & $svi shaders --if-needed $source
                if ($LASTEXITCODE -ne 0) { Write-Host "svi shaders ended with exit code $LASTEXITCODE; starting anyway." }
            }
        }
    }
    if ($WarmPipelines) {
        & $svi warm --used
        if ($LASTEXITCODE -ne 0) { Write-Host "svi warm ended with exit code $LASTEXITCODE; starting anyway." }
    }
    if ($GpuTrace) {
        $ngfx = Resolve-Path 'C:\Program Files\NVIDIA Corporation\Nsight Graphics*\host\windows-desktop-nomad-x64\ngfx.exe' -ErrorAction SilentlyContinue | Select-Object -Last 1
        if (-not $ngfx) { Write-Host 'No Nsight Graphics (ngfx.exe).'; exit 1 }
        & $ngfx.Path --activity 'GPU Trace Profiler' --no-timeout --exe $svi --dir (Get-Location).Path `
            --args "run $((New-Object -ComObject Scripting.FileSystemObject).GetFile($Exe).ShortPath) --console $Console --execute" @($GpuTrace -split ' ')
    } else {
        & $svi run $Exe --console $Console --execute
    }
} finally { Pop-Location }
