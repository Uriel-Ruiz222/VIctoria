$ErrorActionPreference = "Stop"

# === CONFIGURACIÓN DE RUTAS ===
$VictoryDir = $PSScriptRoot
$GameDir    = "C:\Users\uriel\Downloads\GTA6.Xbox.v1.0.2.1-CYBERLEEK"
$GameExe    = Join-Path $GameDir "game_scarlett_master.exe"
$Resolution = "1920x1080"

if (-not (Test-Path $GameExe)) {
    Write-Error "No se encuentra el ejecutable en: $GameExe (edita `$GameDir en iniciar_victory.ps1)"
}

Set-Location $VictoryDir

$env:RUSTUP_HOME      = "$env:USERPROFILE\.rustup"
$env:CARGO_HOME       = "$env:USERPROFILE\.cargo"
$env:CARGO_TARGET_DIR = Join-Path $VictoryDir "target"
$env:RUSTFLAGS        = "-C target-cpu=native -C codegen-units=1"

$VictoryExe = Join-Path $env:CARGO_TARGET_DIR "diag\victory.exe"

if (-not (Test-Path $VictoryExe)) {
    Write-Host "[1/4] No existe victory.exe. Compilando perfil diag..." -ForegroundColor Yellow
    cargo build --locked --profile diag -p victory --features diagnostics
} else {
    Write-Host "[1/4] Binario encontrado: $VictoryExe" -ForegroundColor Green
}

Write-Host "[2/4] Verificando/pretraduciendo shaders..." -ForegroundColor Cyan
& $VictoryExe shaders $GameDir

Write-Host "[3/4] Calentando pipelines usados..." -ForegroundColor Cyan
& $VictoryExe warm --used

Write-Host "[4/4] Iniciando VIctory en modo -Safe a $Resolution..." -ForegroundColor Green
$env:VICTORY_OUTPUT = $Resolution
powershell.exe -NoProfile -ExecutionPolicy Bypass -File ".\scripts\play.ps1" -Safe -Exe $GameExe
