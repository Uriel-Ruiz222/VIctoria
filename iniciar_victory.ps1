<#
.SYNOPSIS
    Lanzador universal portable para VIctory (sin rutas fijas).
#>

$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Windows.Forms

# 1. Usar siempre la carpeta donde está este script (sirve en cualquier disco/PC)
$VictoryDir = $PSScriptRoot
Set-Location $VictoryDir

$ConfigFile = Join-Path $VictoryDir "victory.local.json"
$TargetExeName = "game_scarlett_master.exe"
$GameExe = $null

# 2. Intentar cargar la ruta guardada anteriormente en este PC
if (Test-Path $ConfigFile) {
    try {
        $saved = Get-Content $ConfigFile -Raw | ConvertFrom-Json
        if ($saved.GameExe -and (Test-Path $saved.GameExe)) {
            $GameExe = $saved.GameExe
        }
    } catch { }
}

# 3. Si no existe ruta guardada, buscar en carpetas comunes del usuario actual
if (-not $GameExe) {
    Write-Host "[0/4] Buscando $TargetExeName en el equipo..." -ForegroundColor Cyan
    $searchPaths = @(
        $VictoryDir,
        (Split-Path $VictoryDir -Parent),
        "$env:USERPROFILE\Downloads",
        "$env:USERPROFILE\Desktop",
        "$env:USERPROFILE\Documents"
    ) | Where-Object { $_ -and (Test-Path $_) } | Select-Object -Unique

    foreach ($dir in $searchPaths) {
        $found = Get-ChildItem -Path $dir -Filter $TargetExeName -Recurse -Depth 3 -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($found) {
            $GameExe = $found.FullName
            break
        }
    }
}

# 4. Si sigue sin aparecer, abrir selector visual de Windows para que el usuario lo elija
if (-not $GameExe) {
    Write-Host "[0/4] Selecciona el ejecutable en la ventana emergente..." -ForegroundColor Yellow
    $dialog = New-Object System.Windows.Forms.OpenFileDialog
    $dialog.Title = "Selecciona $TargetExeName"
    $dialog.Filter = "Ejecutables (*.exe)|*.exe"
    $dialog.InitialDirectory = "$env:USERPROFILE\Downloads"

    if ($dialog.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {
        $GameExe = $dialog.FileName
    } else {
        Write-Error "Operación cancelada: no se seleccionó ningún ejecutable."
    }
}

# Guardar la ruta en victory.local.json (ignorado por Git) para futuros arranques
@{ GameExe = $GameExe } | ConvertTo-Json | Set-Content -Path $ConfigFile -Encoding UTF8
$GameDir = Split-Path $GameExe -Parent
Write-Host "Ejecutable configurado: $GameExe" -ForegroundColor Green

# 5. Configurar entorno Rust/Cargo portable en la carpeta del usuario actual
$env:RUSTUP_HOME      = "$env:USERPROFILE\.rustup"
$env:CARGO_HOME       = "$env:USERPROFILE\.cargo"
$env:CARGO_TARGET_DIR = Join-Path $VictoryDir "target"
$env:RUSTFLAGS       = "-C target-cpu=native -C codegen-units=1"

$VictoryExe = Join-Path $env:CARGO_TARGET_DIR "diag\victory.exe"

if (-not (Test-Path $VictoryExe)) {
    Write-Host "[1/4] No existe victory.exe. Compilando perfil diag..." -ForegroundColor Yellow
    cargo build --locked --profile diag -p victory --features diagnostics
} else {
    Write-Host "[1/4] Binario encontrado: $VictoryExe" -ForegroundColor Green
}

# 6. Pretraducir shaders y calentar pipelines
Write-Host "[2/4] Verificando/pretraduciendo shaders..." -ForegroundColor Cyan
& $VictoryExe shaders $GameDir

Write-Host "[3/4] Calentando pipelines usados..." -ForegroundColor Cyan
& $VictoryExe warm --used

# 7. Ajustar resolución segura según VRAM detectada (<= 8 GB -> 1080p)
$gpu = Get-CimInstance Win32_VideoController | Where-Object { $_.AdapterRAM -gt 0 } | Sort-Object AdapterRAM -Descending | Select-Object -First 1
$vramGB = if ($gpu) { [math]::Round($gpu.AdapterRAM / 1GB, 1) } else { 8 }
$Resolution = if ($vramGB -le 8) { "1920x1080" } else { "2560x1440" }

Write-Host "[4/4] Iniciando VIctory en modo -Safe a $Resolution (VRAM detectada: ~$vramGB GB)..." -ForegroundColor Green
$env:VICTORY_OUTPUT = $Resolution
powershell.exe -NoProfile -ExecutionPolicy Bypass -File ".\scripts\play.ps1" -Safe -Exe $GameExe
