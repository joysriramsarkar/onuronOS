# build/qemu-boot.ps1 — Onuron OS QEMU Boot Launcher (Phase 1+2)
param (
    [switch]$Headless,
    [switch]$NoRebuild,
    [switch]$NoDisk,
    [switch]$NoNet,
    # PID 1 override — e.g. "/usr/bin/calculator-nilLang" to boot a NilLang app directly
    [string]$Init = "/init"
)

$ErrorActionPreference = "Stop"
$TOP = Split-Path -Parent $PSScriptRoot
$OUT = Join-Path $TOP "out\qemu-x86_64"
if (-not (Test-Path $OUT) -and (Test-Path (Join-Path $TOP "out\x86_64-generic"))) {
    $OUT = Join-Path $TOP "out\x86_64-generic"
}
$KERNEL = Join-Path $OUT "vmlinuz-virt"
if (-not (Test-Path $KERNEL) -and (Test-Path (Join-Path $OUT "vmlinuz-lts"))) {
    $KERNEL = Join-Path $OUT "vmlinuz-lts"
}
$INITRD = Join-Path $OUT "nilos-initramfs.cpio.gz"
$DISK   = Join-Path $OUT "data.img"
if (-not (Test-Path $DISK) -and (Test-Path (Join-Path $OUT "nilos.img"))) {
    $DISK = Join-Path $OUT "nilos.img"
}

Write-Host "=========================================================" -ForegroundColor Cyan
Write-Host "          Onuron OS QEMU Bootloader (Phase 1+2)              " -ForegroundColor Cyan
Write-Host "=========================================================" -ForegroundColor Cyan

# 1. Check QEMU
$qemu = "C:\Program Files\qemu\qemu-system-x86_64.exe"
if (-not (Test-Path $qemu)) {
    $cmdQemu = Get-Command qemu-system-x86_64 -ErrorAction SilentlyContinue
    if ($cmdQemu) { $qemu = $cmdQemu.Source }
    else {
        Write-Error "QEMU not found! Please install QEMU or add it to PATH."
        exit 1
    }
}
Write-Host "[OK] Using QEMU: $qemu" -ForegroundColor Green

# 2. Create data partition image if missing
if (-not $NoDisk) {
    Write-Host "==> Preparing Onuron OS data partition image..." -ForegroundColor Yellow
    python (Join-Path $TOP "build\mkdisk.py")
    if (-not (Test-Path $DISK)) {
        Write-Host "[WARN] nilos.img not found — booting without persistent disk." -ForegroundColor Yellow
        $NoDisk = $true
    } else {
        Write-Host "[OK]  Data image: $DISK ($([math]::Round((Get-Item $DISK).Length / 1MB, 1)) MB)" -ForegroundColor Green
    }
}

# 3. Build initramfs & download kernel if needed
if (-not $NoRebuild) {
    Write-Host "==> Generating Onuron OS initramfs image..." -ForegroundColor Yellow
    python (Join-Path $TOP "build\mkinitramfs.py")
}

if (-not (Test-Path $KERNEL)) {
    Write-Error "Kernel image missing at $KERNEL"
    exit 1
}
if (-not (Test-Path $INITRD)) {
    Write-Error "Initramfs missing at $INITRD"
    exit 1
}

Write-Host "==> Starting Onuron OS in QEMU..." -ForegroundColor Yellow
Write-Host "    Kernel:    $KERNEL" -ForegroundColor DarkGray
Write-Host "    Initramfs: $INITRD" -ForegroundColor DarkGray
if (-not $NoDisk) {
    Write-Host "    Data Disk: $DISK (virtio-blk -> /dev/vda -> /data)" -ForegroundColor DarkGray
}

# 4. Build QEMU arguments
# /dev/console maps to the LAST console= (empirically verified).
#   - Graphical: VGA (tty0) is last  -> nilshell / app TUI renders INSIDE the
#     QEMU window; keyboard input goes to the window (click it and type).
#   - Headless:  serial (ttyS0) is last -> all I/O in THIS terminal.
$ConsoleOrder = "console=ttyS0 console=tty0"
if ($Headless) { $ConsoleOrder = "console=tty0 console=ttyS0" }

$qemuArgs = @(
    "-m", "1024",
    "-smp", "2",
    "-kernel", $KERNEL,
    "-initrd", $INITRD,
    "-append", "$ConsoleOrder rdinit=$Init init=$Init panic=10 rw"
)

# Persistent data disk (virtio-blk)
if (-not $NoDisk) {
    $qemuArgs += @(
        "-drive", "file=$DISK,format=raw,if=virtio,cache=writeback",
        "-device", "virtio-blk-pci,drive=vda,id=vda"
    )
    $qemuArgs[-3] = "file=$DISK,format=raw,if=none,id=vda_disk,cache=writeback"
    $qemuArgs[-1] = "virtio-blk-pci,drive=vda_disk,id=vda"
}

# Networking (NAT + user mode — no privileges needed)
if (-not $NoNet) {
    $qemuArgs += @(
        "-netdev", "user,id=net0",
        "-device", "virtio-net-pci,netdev=net0"
    )
}

# Serial + display mode
if (-not $Headless) {
    Write-Host "    Mode: Graphical Window + Serial console" -ForegroundColor DarkCyan
    Write-Host "    (QEMU window opens + serial output in this terminal)" -ForegroundColor Gray
    Write-Host "    TIP: Click the QEMU window and type there (console = VGA window)." -ForegroundColor Yellow
    $qemuArgs += @("-vga", "std", "-serial", "stdio")
} else {
    Write-Host "    Mode: Headless — all I/O in this terminal" -ForegroundColor DarkCyan
    Write-Host "    TIP: Type commands directly here." -ForegroundColor Yellow
    $qemuArgs += @("-nographic", "-serial", "mon:stdio")
}

# App-as-init (-Init): the app becomes PID 1 with stdin/stdout = /dev/console,
# which maps to the LAST console= — the QEMU VGA window in graphical mode, or
# this terminal in headless mode (see $ConsoleOrder above). Also, Onuron OS's
# OOBE/lockscreen UI does not exist when a custom app is PID 1.
if ($Init -ne "/init") {
    Write-Host ""
    Write-Host "=========================================================" -ForegroundColor Green
    Write-Host "  🧮 App-as-init: $Init" -ForegroundColor Green
    if ($Headless) {
        Write-Host "    The calculator runs in THIS terminal." -ForegroundColor White
        Write-Host "    Type like:  52+63   then Enter" -ForegroundColor Yellow
    } else {
        Write-Host "    The calculator TUI runs INSIDE the QEMU window —" -ForegroundColor White
        Write-Host "    a colored window with display + keypad + history." -ForegroundColor Gray
        Write-Host "    CLICK the QEMU window, then type like:  52+63" -ForegroundColor Yellow
        Write-Host "    (this terminal only shows the kernel boot log)" -ForegroundColor Gray
    }
    Write-Host "    Quit:       exit    (PID 1 exit = auto-reboot in 10s)" -ForegroundColor Gray
    Write-Host "=========================================================" -ForegroundColor Green
} else {
    Write-Host ""
    Write-Host "=========================================================" -ForegroundColor Cyan
    Write-Host "  Onuron OS UI Controls (once booted):" -ForegroundColor White
    Write-Host "    Interact IN THE QEMU window (click it first)" -ForegroundColor Yellow
    Write-Host "    OOBE Wizard:  Follow on-screen prompts" -ForegroundColor Gray
    Write-Host "    Lockscreen:   Enter your PIN" -ForegroundColor Gray
    Write-Host "    Home:         Type 1-8 and Enter to open apps" -ForegroundColor Gray
    Write-Host "    Apps:         Type 'back' or 'home' to navigate" -ForegroundColor Gray
    Write-Host "    Quit QEMU:    Close the window (or Ctrl+A then X if headless)" -ForegroundColor Gray
    Write-Host "=========================================================" -ForegroundColor Cyan
}
Write-Host ""

& $qemu @qemuArgs
