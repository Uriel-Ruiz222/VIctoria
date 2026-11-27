# VIctory — Capa de Compatibilidad Direct3D 12 (Fork AMD)

Entorno y herramientas de traducción y compatibilidad en tiempo de ejecución para ejecutar aplicaciones gráficas basadas en Direct3D 12 sobre sistemas Windows con hardware AMD.

> **Nota:** Este repositorio contiene únicamente código fuente, scripts de compilación y herramientas de diagnóstico. No incluye archivos propietarios, binarios precompilados ni contenido protegido por derechos de autor.

---

## Características principales

- **Traducción de shaders y pipelines:** Precompilación offline (`shaders`) y calentamiento selectivo (`warm --used`) para reducir tirones (*stuttering*) durante la ejecución.
- **Modo seguro (`-Safe`):** Configuración conservadora orientada a contener el consumo de VRAM y evitar bloqueos del controlador gráfico en tarjetas de 8 GB.
- **Perfil de diagnóstico:** Instrumentación integrada (`--profile diag --features diagnostics`) para registrar tiempos de fotograma (`ms/frame`), uso de memoria y errores de dispositivo.

---

## Requisitos del sistema

| Componente | Mínimo recomendado | Entorno de referencia probado |
| :--- | :--- | :--- |
| **Sistema operativo** | Windows 10 / 11 x64 | Windows 11 x64 |
| **Procesador** | 6 núcleos / 12 hilos | AMD Ryzen 7 5800X (8C / 16T) |
| **Tarjeta gráfica** | Compatible con Direct3D 12 (SM 6.6) | AMD Radeon RX 6600 (8 GB VRAM) |
| **Memoria RAM** | 16 GB + archivo de paginación amplio | 16–32 GB RAM + 32 GB paginación |
| **Toolchain** | Rust (`msvc`) + Visual Studio 2022 Build Tools | `rustc` stable + MSVC x64 |

---

## Estructura del repositorio

```text
Victory/
├── scripts/
│   └── play.ps1          # Script de lanzamiento con control de resolución y modo seguro
├── src/                  # Código fuente en Rust del traductor y runtime
├── Cargo.toml            # Manifiesto de dependencias y perfiles de compilación
├── Cargo.lock            # Versiones exactas bloqueadas para compilación reproducible
├── victory.toml          # Configuración local de salida, cachés y modo diagnóstico
└── README.md             # Documentación del proyecto
```

---

## Compilación desde el código fuente

### 1. Prerrequisitos

1. Instalar **Rust** (`x86_64-pc-windows-msvc`) mediante `rustup`:

```powershell
winget install --id Rustlang.Rustup -e --source winget
```

2. Instalar **Visual Studio 2022 Build Tools** con la carga de trabajo de C++ (`link.exe`):

```powershell
winget install --id Microsoft.VisualStudio.2022.BuildTools -e --source winget --override "--wait --passive --add Microsoft.VisualStudio.Workload.VCTools --add Microsoft.VisualStudio.Component.VC.Tools.x86.x64 --includeRecommended"
```

### 2. Compilar el binario de diagnóstico

> **Importante sobre unidades `exFAT`:** Si el código fuente está en un disco externo formateado en `exFAT`, mantén `CARGO_HOME` en una unidad `NTFS` (como `C:\Users\<usuario>\.cargo`) para evitar errores de marcas de tiempo (`os error 87`) al desempaquetar *crates*.

```powershell
$env:RUSTUP_HOME = "$env:USERPROFILE\.rustup"
$env:CARGO_HOME = "$env:USERPROFILE\.cargo"
$env:RUSTFLAGS = "-C target-cpu=native -C codegen-units=1"

cargo build --locked --profile diag -p victory --features diagnostics
```

El binario resultante se generará en `target\diag\victory.exe`.

---

## Uso y ejecución

### 1. Pretraducir shaders y calentar pipelines

Ejecutar antes del primer arranque sobre la carpeta del ejecutable de destino (ambos comandos pueden detenerse con `Ctrl+C` y reanudarse más tarde):

```powershell
.\target\diag\victory.exe shaders "RUTA_A_LA_CARPETA_DEL_EJECUTABLE"
.\target\diag\victory.exe warm --used
```

### 2. Arranque en modo seguro (Recomendado para GPUs de 8 GB VRAM)

Fija la resolución de salida a `1920x1080` y arranca con `-Safe` para evitar desbordar la memoria de vídeo:

```powershell
$env:VICTORY_OUTPUT = "1920x1080"
powershell.exe -NoProfile -ExecutionPolicy Bypass -File ".\scripts\play.ps1" -Safe -Exe "RUTA_A_LA_CARPETA_DEL_EJECUTABLE\game_scarlett_master.exe"
```

### 3. Activar parches experimentales de rendimiento

Una vez verificada la estabilidad base en `-Safe`, puedes habilitar optimizaciones adicionales mediante `-More`:

```powershell
$env:VICTORY_OUTPUT = "1920x1080"
powershell.exe -NoProfile -ExecutionPolicy Bypass -File ".\scripts\play.ps1" -Safe -Exe "RUTA_A_LA_CARPETA_DEL_EJECUTABLE\game_scarlett_master.exe" -More (@{ VICTORY_PORT_CONSTANTS='1'; VICTORY_PORT_DESCRIPTORS='1' })
```

---

## Configuración (`victory.toml`)

Ejemplo de configuración base para limitar consumo de VRAM y organizar las cachés locales:

```toml
[display]
output = "1920x1080"
vsync = false

[cache]
shader_cache_dir = "./cache/shaders"
pipeline_cache_dir = "./cache/pipelines"

[runtime]
safe_mode = true
diagnostics = true
```

---

## Solución de problemas frecuentes

- **`error: linker 'link.exe' not found`:** Falta instalar el paquete *Desktop development with C++* dentro de Visual Studio 2022 Build Tools.
- **`failed to set mtime ... (os error 87)`:** La caché de Cargo (`CARGO_HOME`) apunta a una partición `exFAT`. Redirige `CARGO_HOME` a `C:\Users\<usuario>\.cargo` (NTFS).
- **`DXGI_ERROR_DEVICE_HUNG` o cierre del controlador gráfico AMD:** Reduce `VICTORY_OUTPUT` a `"1280x720"`, mantén activo `-Safe` y amplía el archivo de paginación de Windows a al menos 32 GB.
