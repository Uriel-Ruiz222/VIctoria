//! Lanzador nativo de VIctory. Hace los pasos de `iniciar_victory.ps1` sin
//! arrancar PowerShell (ni dos veces, como hacía el script con `play.ps1`):
//!
//! 0. Busca `game_scarlett_master.exe` (ruta guardada, carpetas habituales o
//!    selector de Windows) y la guarda en `victory.local.json`.
//! 1. Elige `victory.exe`: el precompilado para este procesador
//!    (`precompilado\victory-znver3.exe` en un Ryzen Zen 3 como el 5800X) o el
//!    compilado aquí (`target\juego`, LTO completo, sin diagnósticos).
//! 2. Pretraduce shaders (solo si cambió el emulador o la carpeta del juego).
//! 3. Prepara los pipelines que partidas anteriores usaron (`warm --used`).
//! 4. Arranca con la resolución según la VRAM real (DXGI) y el modo recordado
//!    (máximo → rápido → seguro), con prioridad por encima de lo normal. Si el
//!    juego falla, ofrece el modo siguiente y lo recuerda.
//!
//! Opciones: `--modo maximo|rapido|seguro`, `--resolucion 720|936|1080|1440`,
//! `--calidad baja|normal|alta`, `--preparar` (repite los shaders),
//! `--recompilar` (compila aquí aunque haya precompilado), `--comprobar`
//! (enseña lo que haría, sin arrancar nada).

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail};

const TARGET_EXE: &str = "game_scarlett_master.exe";
const CONFIG_FILE: &str = "victory.local.json";
/// Perfil de cargo con el que se compila aquí (Cargo.toml, `[profile.juego]`).
const PROFILE: &str = "juego";
/// Variables de rutas que `play.ps1` conserva de la ventana.
const PATH_VARS: [&str; 5] = [
    "VICTORY_CONFIG",
    "VICTORY_GAME_DIR",
    "VICTORY_CACHE_DIR",
    "VICTORY_DATA_DIR",
    "VICTORY_FIDELITYFX_DIR",
];
/// Ajustes comunes de `scripts\play.ps1` (`VICTORY_D3D12_DRED` se quita: solo
/// existe en la compilación de diagnóstico), más `VICTORY_PIPELINE_BOOK`: el
/// juego apunta los pipelines que crea, que es lo que `warm --used` prepara
/// antes de la partida siguiente (sin él no tiene nada que preparar).
const BASE_SETTINGS: [(&str, &str); 15] = [
    ("VICTORY_TEXTURE_NO_WAIT", "1"),
    ("VICTORY_RELAY", "2"),
    ("VICTORY_WIDE_BACK", "1"),
    ("VICTORY_CARD_REHASH_RUNS", "1"),
    ("VICTORY_JOIN_COPIES", "1"),
    ("VICTORY_INDIRECT_WINDOW", "1"),
    ("VICTORY_RELAY_COPY", "1"),
    ("VICTORY_CARD_STEPS", "2"),
    ("VICTORY_INDIRECT_BATCH", "2"),
    ("VICTORY_MAP_THREADS", "1"),
    ("VICTORY_TITLE_PRIORITIES", "0"),
    ("VICTORY_CARD_AWAKE", "1"),
    ("VICTORY_SHOW_AFTER", "1"),
    ("VICTORY_AMBIENT", "0.8"),
    ("VICTORY_PIPELINE_BOOK", "1"),
];
/// `play.ps1 -Safe`: sin las vías nuevas.
const SAFE_EXTRA: [(&str, &str); 2] = [("VICTORY_UNDER_WIDE", "0"), ("VICTORY_LAND_ECHO", "0")];
/// `play.ps1` sin `-Safe`: llamadas traducidas en 8 hilos, envíos unidos y
/// texturas por adelantado (docs/findings.md: 75 → 68 → ~63 ms por fotograma).
const FAST_EXTRA: [(&str, &str); 3] =
    [("VICTORY_THIN", "1"), ("VICTORY_JOIN_PARTS", "8"), ("VICTORY_UPLOAD_AHEAD", "1")];
/// Los "parches experimentales de rendimiento" del README (memoria de
/// constantes compartida con la tarjeta y descriptores marcados: ~15 ms menos
/// de trabajo por fotograma en un hilo) y las texturas en la tarjeta solo con
/// los niveles que el juego tiene (docs/README-fxceless.md: 2,2 a 3 GB menos
/// de memoria de la gráfica). Apagados por defecto en el proyecto.
const MAX_EXTRA: [(&str, &str); 3] = [
    ("VICTORY_PORT_CONSTANTS", "1"),
    ("VICTORY_PORT_DESCRIPTORS", "1"),
    ("VICTORY_LEVELS_ON_DEMAND", "1"),
];
/// El juego puede reservar 40-46 GB (docs/findings.md): RAM + archivo de
/// paginación por debajo de esto avisa.
const COMMIT_WANTED_GB: f64 = 60.0;
/// Con esta VRAM o menos (una RX 6600 de 8 GB da ~7,98) la gráfica es el freno.
const SMALL_VRAM_GB: f64 = 8.5;
/// Código de salida de un proceso cortado con Ctrl+C o al cerrar la ventana
/// (STATUS_CONTROL_C_EXIT): lo quiso el usuario, no es un fallo.
const CTRL_C_EXIT: i32 = 0xC000_013A_u32 as i32;

static COLORS: AtomicBool = AtomicBool::new(false);

/// De más rápido a más estable. Si un modo falla, el lanzador ofrece el
/// siguiente y recuerda el que funciona.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Maximo,
    Rapido,
    Seguro,
}

impl Mode {
    fn key(self) -> &'static str {
        match self {
            Mode::Maximo => "maximo",
            Mode::Rapido => "rapido",
            Mode::Seguro => "seguro",
        }
    }
    fn parse(s: &str) -> Option<Mode> {
        match s.trim().to_lowercase().as_str() {
            "maximo" | "máximo" => Some(Mode::Maximo),
            "rapido" | "rápido" => Some(Mode::Rapido),
            "seguro" | "safe" => Some(Mode::Seguro),
            _ => None,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Mode::Maximo => "MÁXIMO (rápido + parches experimentales)",
            Mode::Rapido => "RÁPIDO",
            Mode::Seguro => "SEGURO",
        }
    }
    fn lower(self) -> Option<Mode> {
        match self {
            Mode::Maximo => Some(Mode::Rapido),
            Mode::Rapido => Some(Mode::Seguro),
            Mode::Seguro => None,
        }
    }
    fn settings(self) -> Vec<(&'static str, &'static str)> {
        let mut s = BASE_SETTINGS.to_vec();
        match self {
            Mode::Seguro => s.extend(SAFE_EXTRA),
            Mode::Rapido => s.extend(FAST_EXTRA),
            Mode::Maximo => s.extend(FAST_EXTRA.into_iter().chain(MAX_EXTRA)),
        }
        s
    }
}

/// Lo que se guarda en victory.local.json.
#[derive(Default, Debug, PartialEq)]
struct Saved {
    game_exe: Option<PathBuf>,
    mode: Option<Mode>,
    /// Qué emulador y qué carpeta tradujeron ya todos los shaders.
    shaders_done: Option<String>,
}

/// Las opciones de la línea de órdenes.
#[derive(Default, Debug)]
struct Args {
    mode: Option<String>,
    resolution: Option<String>,
    quality: Option<String>,
    check: bool,
    prepare: bool,
    rebuild: bool,
    unknown: Vec<String>,
}

/// Cómo terminó el juego.
#[derive(PartialEq, Debug)]
enum Ending {
    Fine,
    /// Ctrl+C o la ventana cerrada.
    Stopped,
    Failed,
}

fn main() -> ExitCode {
    COLORS.store(enable_colors(), Ordering::Relaxed);
    match run() {
        Ok(code) => code,
        Err(e) => {
            say(31, &format!("Error: {e:#}"));
            pause();
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode> {
    let args = parse_args(std::env::args().skip(1));
    for a in &args.unknown {
        say(33, &format!("Aviso: opción desconocida «{a}», no se usa."));
    }
    let root = find_root()?;
    let config = root.join(CONFIG_FILE);
    let mut saved = parse_saved(&fs::read_to_string(&config).unwrap_or_default());

    // 0. El ejecutable del juego y el modo.
    let game_exe = match saved.game_exe.clone().filter(|p| p.is_file()) {
        Some(p) => p,
        None => {
            say(36, &format!("[0/4] Buscando {TARGET_EXE} en el equipo..."));
            match search_common(&root) {
                Some(p) => p,
                None => {
                    say(33, "[0/4] Selecciona el ejecutable en la ventana emergente...");
                    pick_file().context("operación cancelada: no se seleccionó ningún ejecutable")?
                }
            }
        }
    };
    let asked_mode = args.mode.as_deref().and_then(|m| {
        let parsed = Mode::parse(m);
        if parsed.is_none() {
            say(33, &format!("Aviso: modo «{m}» desconocido (maximo, rapido o seguro); uso el recordado."));
        }
        parsed
    });
    let mut mode = asked_mode.or(saved.mode).unwrap_or(Mode::Maximo);
    if saved.game_exe.as_deref() != Some(game_exe.as_path()) {
        saved.shaders_done = None;
    }
    saved.game_exe = Some(game_exe.clone());
    saved.mode = Some(mode);
    if !args.check {
        store(&config, &saved);
    }
    let game_dir = game_exe.parent().context("el ejecutable no tiene carpeta")?.to_path_buf();
    say(32, &format!("Ejecutable configurado: {}", game_exe.display()));

    let (cpu_name, rustflags) = cpu_flags();
    let vram = vram_gb();
    let commit = commit_limit_gb();
    let res = resolution(vram, args.resolution.as_deref());
    let built = root.join("target").join(PROFILE).join("victory.exe");
    let stamp = root.join("target").join(PROFILE).join("victory.cpu");
    let built_ok = built.is_file() && fs::read_to_string(&stamp).is_ok_and(|s| s.trim() == rustflags);
    let prebuilt = prebuilt_path(&root, &rustflags).filter(|p| p.is_file());

    // `--comprobar`: enseña lo que haría, sin compilar ni arrancar nada.
    if args.check {
        let (q_name, scale) = quality(mode, vram, args.quality.as_deref());
        let binary = match (&prebuilt, args.rebuild, built_ok) {
            (Some(p), false, _) => format!("{} (precompilado)", p.display()),
            (_, false, true) => format!("{} (listo)", built.display()),
            _ => format!("{} (se compilará aquí)", built.display()),
        };
        println!("Carpeta VIctory: {}", root.display());
        println!("Procesador:      {cpu_name}  ({rustflags})");
        println!("victory.exe:     {binary}");
        println!("Gráfica:         {}", describe(vram));
        println!("Resolución:      {res}, calidad {q_name} (dibuja a {})", render_size(res, scale));
        println!(
            "Memoria:         {}",
            commit.map_or("no detectada".into(), |(ram, total)| format!(
                "{ram:.0} GB de RAM + {:.0} GB de archivo de paginación",
                total - ram
            ))
        );
        println!("Modo:            {}", mode.label());
        println!(
            "Shaders:         {}",
            if saved.shaders_done.is_some() { "ya traducidos (si no cambia el emulador)" } else { "se traducirán" }
        );
        return Ok(ExitCode::SUCCESS);
    }

    // Desde aquí Ctrl+C corta el paso en curso (compilar, traducir, preparar o
    // el juego), no el lanzador.
    survive_ctrl_c();

    // 1. victory.exe.
    let victory = match (&prebuilt, args.rebuild) {
        (Some(p), false) => {
            say(32, &format!("[1/4] Emulador precompilado para {cpu_name}: {}", p.display()));
            p.clone()
        }
        _ if built_ok && !args.rebuild => {
            say(32, &format!("[1/4] Emulador listo: {} (para {cpu_name})", built.display()));
            built.clone()
        }
        _ => {
            say(33, &format!("[1/4] Compilando el emulador optimizado para {cpu_name} (tarda varios minutos)..."));
            let status = Command::new("cargo")
                .args(["build", "--locked", "--profile", PROFILE, "-p", "victory"])
                .current_dir(&root)
                .env("CARGO_TARGET_DIR", root.join("target"))
                .env("RUSTFLAGS", &rustflags)
                .status()
                .map_err(|e| {
                    if e.kind() == std::io::ErrorKind::NotFound {
                        anyhow::anyhow!(
                            "no encuentro cargo: instala Rust (README) o copia la carpeta «precompilado» desde el PC donde se compiló"
                        )
                    } else {
                        anyhow::anyhow!("no se pudo ejecutar cargo: {e}")
                    }
                })?;
            if !status.success() || !built.is_file() {
                bail!("falló la compilación del emulador ({status})");
            }
            if let Err(e) = fs::write(&stamp, &rustflags) {
                say(33, &format!("Aviso: no se pudo guardar {}: {e}", stamp.display()));
            }
            built.clone()
        }
    };

    // 2. Shaders: el emulador traduce los que falten mientras juegas, pero
    // hacerlo antes evita tirones. Se repite solo si cambió el emulador o la
    // carpeta del juego (leerla entera cada vez puede tardar mucho).
    let shaders_key = shaders_key(&victory, &game_dir);
    if !args.prepare && shaders_key.is_some() && saved.shaders_done == shaders_key {
        say(32, "[2/4] Shaders ya traducidos para este emulador (--preparar para repetirlo).");
    } else {
        say(36, "[2/4] Traduciendo shaders (la primera vez tarda; Ctrl+C para saltarlo)...");
        let mut cmd = Command::new(&victory);
        cmd.arg("shaders").arg(&game_dir).current_dir(&root);
        set_env(&mut cmd, &[]);
        if step(&mut cmd, "shaders") {
            saved.shaders_done = shaders_key;
            store(&config, &saved);
        }
    }

    // 3. Pipelines que partidas anteriores usaron (unos 2.000 de los 84.000
    // que crea el juego): lo ya hecho se salta. En la primera partida no hay.
    say(36, "[3/4] Preparando pipelines de partidas anteriores (Ctrl+C para saltarlo)...");
    let mut cmd = Command::new(&victory);
    cmd.args(["warm", "--used"]).current_dir(&root);
    set_env(&mut cmd, &[]);
    step(&mut cmd, "warm");

    if let Some((ram, total)) = commit
        && total < COMMIT_WANTED_GB
    {
        say(
            33,
            &format!(
                "Aviso: RAM + archivo de paginación = {total:.0} GB y el juego puede usar 40-46 GB. \
                 Pon el archivo de paginación en {:.0} GB o más (tamaño fijo) para evitar cierres.",
                (COMMIT_WANTED_GB - ram).max(32.0).ceil()
            ),
        );
    }

    // 4. Arranque. Si falla, se ofrece el modo siguiente y se recuerda.
    loop {
        let (q_name, scale) = quality(mode, vram, args.quality.as_deref());
        say(32, &format!("[4/4] Iniciando VIctory en modo {} a {res} ({})...", mode.label(), describe(vram)));
        say(32, &format!("      Calidad {q_name}: el juego dibuja a {} y lo amplía.", render_size(res, scale)));
        let mut cmd = Command::new(&victory);
        cmd.arg("run").arg(&game_exe).arg("--execute").current_dir(&root);
        let mut env = mode.settings();
        env.push(("VICTORY_OUTPUT", res));
        if let Some(sc) = scale {
            env.push(("VICTORY_RENDER_SCALE", sc));
        }
        set_env(&mut cmd, &env);
        above_normal(&mut cmd);

        let status = cmd.status().context("no se pudo arrancar victory.exe")?;
        match ending(status.code()) {
            Ending::Fine => return Ok(ExitCode::SUCCESS),
            Ending::Stopped => {
                say(33, "Juego cerrado con Ctrl+C o cerrando la ventana.");
                return Ok(ExitCode::SUCCESS);
            }
            Ending::Failed => {}
        }
        say(31, &format!("VIctory terminó con error ({}) en modo {}.", describe_code(status.code()), mode.label()));
        let Some(next) = mode.lower() else {
            say(31, "Ya estás en el modo más estable. Mira crashes.log en la carpeta de VIctory.");
            pause();
            return Ok(ExitCode::FAILURE);
        };
        if !ask(&format!("¿Volver a abrirlo en modo {} y usarlo desde ahora? (s/n) ", next.label())) {
            return Ok(ExitCode::FAILURE);
        }
        mode = next;
        saved.mode = Some(mode);
        store(&config, &saved);
    }
}

fn parse_args(args: impl Iterator<Item = String>) -> Args {
    let mut out = Args::default();
    let mut args = args.peekable();
    while let Some(arg) = args.next() {
        let (name, inline) = match arg.split_once('=') {
            Some((n, v)) => (n.to_string(), Some(v.to_string())),
            None => (arg.clone(), None),
        };
        let mut value = || inline.clone().or_else(|| args.next_if(|a| !a.starts_with("--")));
        match name.as_str() {
            "--modo" => out.mode = value(),
            "--resolucion" | "--resolución" => out.resolution = value(),
            "--calidad" => out.quality = value(),
            "--comprobar" => out.check = true,
            "--preparar" => out.prepare = true,
            "--recompilar" => out.rebuild = true,
            _ => out.unknown.push(arg),
        }
    }
    out
}

/// La raíz del repositorio: la carpeta con `.victory-root`, buscando desde
/// donde está este .exe (sirve en la raíz o en `target\release`).
fn find_root() -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let cwd = std::env::current_dir()?;
    exe.ancestors()
        .chain(cwd.ancestors())
        .find(|d| d.join(".victory-root").is_file())
        .map(Path::to_path_buf)
        .context("no encuentro la carpeta de VIctory (falta .victory-root); pon el lanzador dentro de ella")
}

fn home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default()
}

/// Lee un texto `"clave": "valor"` de victory.local.json.
fn json_str(text: &str, key: &str) -> Option<String> {
    let quoted = format!("\"{key}\"");
    let rest = &text[text.find(&quoted)? + quoted.len()..];
    let rest = rest.trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    loop {
        match chars.next()? {
            '"' => break,
            '\\' => match chars.next()? {
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                }
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                c => out.push(c),
            },
            c => out.push(c),
        }
    }
    Some(out)
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn parse_saved(text: &str) -> Saved {
    Saved {
        game_exe: json_str(text, "GameExe").filter(|s| !s.is_empty()).map(PathBuf::from),
        mode: json_str(text, "Modo").and_then(|m| Mode::parse(&m)),
        shaders_done: json_str(text, "ShadersHechos").filter(|s| !s.is_empty()),
    }
}

fn saved_text(saved: &Saved) -> String {
    let mut fields = Vec::new();
    if let Some(exe) = &saved.game_exe {
        fields.push(format!("    \"GameExe\":  \"{}\"", json_escape(&exe.to_string_lossy())));
    }
    if let Some(mode) = saved.mode {
        fields.push(format!("    \"Modo\":  \"{}\"", mode.key()));
    }
    if let Some(done) = &saved.shaders_done {
        fields.push(format!("    \"ShadersHechos\":  \"{}\"", json_escape(done)));
    }
    format!("{{\n{}\n}}\n", fields.join(",\n"))
}

/// Guarda victory.local.json; si no se puede, avisa y sigue (solo se pierde
/// lo recordado). Escribe a un fichero aparte y lo renombra: un corte a
/// mitad no deja el fichero roto.
fn store(config: &Path, saved: &Saved) {
    let tmp = config.with_extension("json.tmp");
    let result = fs::write(&tmp, saved_text(saved)).and_then(|()| fs::rename(&tmp, config));
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        say(33, &format!("Aviso: no se pudo guardar {}: {e}", config.display()));
    }
}

/// Busca el ejecutable (hasta 3 subcarpetas de profundidad) en las carpetas
/// habituales, como el script.
fn search_common(root: &Path) -> Option<PathBuf> {
    let home = home_dir();
    let mut dirs: Vec<PathBuf> = vec![root.to_path_buf()];
    dirs.extend(root.parent().map(Path::to_path_buf));
    if !home.as_os_str().is_empty() {
        for sub in ["Downloads", "Desktop", "Documents"] {
            dirs.push(home.join(sub));
        }
    }
    let mut seen = Vec::new();
    for dir in dirs {
        if !dir.is_dir() || seen.contains(&dir) {
            continue;
        }
        let found = walkdir::WalkDir::new(&dir)
            .max_depth(4)
            .into_iter()
            .filter_entry(|e| e.depth() == 0 || e.file_name() != OsStr::new("target"))
            .filter_map(Result::ok)
            .find(|e| e.file_type().is_file() && e.file_name().eq_ignore_ascii_case(TARGET_EXE));
        if let Some(e) = found {
            return Some(e.into_path());
        }
        seen.push(dir);
    }
    None
}

#[cfg(windows)]
fn pick_file() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let filter: Vec<u16> = "Ejecutables (*.exe)\0*.exe\0\0".encode_utf16().collect();
    let title = wide(&format!("Selecciona {TARGET_EXE}"));
    let initial = wide(&home_dir().join("Downloads").to_string_lossy());
    let mut buf = vec![0u16; 32768];
    // SAFETY: OPENFILENAMEW is a plain C struct; all-zero is its documented empty state.
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = size_of::<OPENFILENAMEW>() as u32;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = buf.as_mut_ptr();
    ofn.nMaxFile = buf.len() as u32;
    ofn.lpstrTitle = title.as_ptr();
    ofn.lpstrInitialDir = initial.as_ptr();
    ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
    // SAFETY: every pointer in `ofn` points at a live, NUL-terminated buffer of the stated size.
    if unsafe { GetOpenFileNameW(&mut ofn) } == 0 {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(PathBuf::from(std::ffi::OsString::from_wide(&buf[..len])))
}

#[cfg(not(windows))]
fn pick_file() -> Option<PathBuf> {
    None
}

/// VRAM dedicada de la mejor tarjeta, en GB, leída de DXGI (el dato de WMI
/// que usaba el script se queda en 4 GB como máximo).
#[cfg(windows)]
fn vram_gb() -> Option<f64> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1};
    // SAFETY: plain DXGI calls; the factory and adapters are reference-counted COM objects.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut best = 0usize;
        let mut i = 0;
        while let Ok(adapter) = factory.EnumAdapters1(i) {
            if let Ok(desc) = adapter.GetDesc1()
                && desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) == 0
            {
                best = best.max(desc.DedicatedVideoMemory);
            }
            i += 1;
        }
        (best > 0).then(|| best as f64 / (1u64 << 30) as f64)
    }
}

#[cfg(not(windows))]
fn vram_gb() -> Option<f64> {
    None
}

/// Opciones de compilación para el procesador de este PC. En un Ryzen Zen 3
/// (AMD familia 25, modelo 33: 5600X/5800X/5900X/5950X; o 80: 5600G/5700G)
/// se nombra `znver3`; en otro, `native`. Como cambian entre PCs, el emulador
/// se recompila al cambiar de equipo: nunca corre uno hecho para otro
/// procesador.
fn cpu_flags() -> (String, String) {
    cpu_flags_for(&std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_default())
}

fn cpu_flags_for(id: &str) -> (String, String) {
    let zen3 = id.contains("AuthenticAMD")
        && (id.contains("Family 25 Model 33 ") || id.contains("Family 25 Model 80 "));
    let (name, cpu) =
        if zen3 { ("Ryzen Zen 3 (como el 5800X)".to_string(), "znver3") } else { (id.to_string(), "native") };
    (name, format!("-C target-cpu={cpu} -C codegen-units=1"))
}

/// `precompilado\victory-<cpu>.exe` para estas opciones (no hay para `native`).
fn prebuilt_path(root: &Path, rustflags: &str) -> Option<PathBuf> {
    rustflags
        .split_whitespace()
        .find_map(|f| f.strip_prefix("target-cpu="))
        .filter(|cpu| *cpu != "native")
        .map(|cpu| root.join("precompilado").join(format!("victory-{cpu}.exe")))
}

/// Identifica el emulador (tamaño y fecha) y la carpeta del juego: si cambia
/// alguno, los shaders se vuelven a traducir.
fn shaders_key(victory: &Path, game_dir: &Path) -> Option<String> {
    let meta = fs::metadata(victory).ok()?;
    let modified = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    Some(format!("{}-{}|{}", meta.len(), modified, game_dir.display()))
}

/// Salida del juego (el juego dibuja a una parte y amplía): `--resolucion
/// 720|936|1080|1440` la fija; si no, según la memoria de la gráfica. Con
/// 8 GB o menos (RX 6600) 720p: la tarjeta es el freno y se llena.
fn resolution(vram: Option<f64>, asked: Option<&str>) -> &'static str {
    if let Some(a) = asked {
        match a.trim().trim_end_matches(['p', 'P']) {
            "720" | "1280x720" => return "1280x720",
            "936" | "1664x936" => return "1664x936",
            "1080" | "1920x1080" => return "1920x1080",
            "1440" | "2560x1440" => return "2560x1440",
            _ => say(33, &format!("Aviso: resolución «{a}» desconocida (720, 936, 1080 o 1440); elijo yo.")),
        }
    }
    match vram.unwrap_or(8.0) {
        v if v <= SMALL_VRAM_GB => "1280x720",
        v if v <= 12.5 => "1920x1080",
        _ => "2560x1440",
    }
}

fn describe(vram: Option<f64>) -> String {
    match vram {
        None => "VRAM no detectada".into(),
        Some(v) if v < 1.0 => "gráfica integrada, comparte la RAM".into(),
        Some(v) => format!("VRAM detectada: ~{v:.1} GB"),
    }
}

/// Escala a la que el juego dibuja antes de ampliar (`VICTORY_RENDER_SCALE`;
/// sin ella, la del juego: 2/3). `--calidad baja|normal|alta` la fija salvo en
/// modo SEGURO, que deja la del juego. Sin `--calidad`, baja (0,5) solo en
/// MÁXIMO con 8 GB o menos: si falla, el modo RÁPIDO ya no la usa.
fn quality(mode: Mode, vram: Option<f64>, asked: Option<&str>) -> (&'static str, Option<&'static str>) {
    if mode == Mode::Seguro {
        return ("normal (modo seguro)", None);
    }
    match asked.map(|a| a.trim().to_lowercase()).as_deref() {
        Some("baja") => return ("baja", Some("0.5")),
        Some("normal") => return ("normal", None),
        Some("alta") => return ("alta", Some("1.0")),
        Some(other) => say(33, &format!("Aviso: calidad «{other}» desconocida (baja, normal o alta); elijo yo.")),
        None => {}
    }
    if mode == Mode::Maximo && vram.unwrap_or(8.0) <= SMALL_VRAM_GB {
        ("baja", Some("0.5"))
    } else {
        ("normal", None)
    }
}

fn render_size(res: &str, scale: Option<&str>) -> String {
    let s: f64 = scale.and_then(|s| s.parse().ok()).unwrap_or(2.0 / 3.0);
    let (w, h) = res.split_once('x').unwrap_or(("0", "0"));
    let px = |v: &str| (v.parse::<f64>().unwrap_or(0.0) * s).round();
    format!("{}x{}", px(w), px(h))
}

/// Como play.ps1: fuera los VICTORY_* heredados (salvo las rutas) y dentro
/// los ajustes. Traducir y preparar van sin ajustes (como en el script): la
/// clave de sus cachés solo depende de los ajustes del traductor, que ningún
/// modo cambia, así que el juego aprovecha lo que dejan.
fn set_env(cmd: &mut Command, settings: &[(&str, &str)]) {
    for (key, _) in std::env::vars_os() {
        let k = key.to_string_lossy();
        if k.to_ascii_uppercase().starts_with("VICTORY_") && !PATH_VARS.iter().any(|p| p.eq_ignore_ascii_case(&k)) {
            cmd.env_remove(&key);
        }
    }
    cmd.envs(settings.iter().copied());
}

fn ending(code: Option<i32>) -> Ending {
    match code {
        Some(0) => Ending::Fine,
        Some(CTRL_C_EXIT) => Ending::Stopped,
        _ => Ending::Failed,
    }
}

fn describe_code(code: Option<i32>) -> String {
    match code.map(|c| c as u32) {
        None => "sin código".into(),
        Some(0x887A_0005) => "la gráfica se reinició (DXGI_ERROR_DEVICE_REMOVED)".into(),
        Some(0xC000_0005) => "acceso a memoria no válido (0xC0000005)".into(),
        Some(0xC000_0409) => "cierre forzado (0xC0000409)".into(),
        Some(101) => "error interno del emulador (101)".into(),
        Some(c) if c > 0xFFFF => format!("código {c:#010X}"),
        Some(c) => format!("código {c}"),
    }
}

/// Ctrl+C (o cerrar la ventana) corta el proceso hijo, no este lanzador.
#[cfg(windows)]
fn survive_ctrl_c() {
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
    unsafe extern "system" fn handled(_: u32) -> windows_sys::core::BOOL {
        1
    }
    // SAFETY: `handled` is a valid handler for the life of the process.
    unsafe { SetConsoleCtrlHandler(Some(handled), 1) };
}

#[cfg(not(windows))]
fn survive_ctrl_c() {}

/// Colores ANSI en la consola de Windows (sin esto, la consola clásica
/// enseña los códigos como texto).
#[cfg(windows)]
fn enable_colors() -> bool {
    use windows_sys::Win32::System::Console::{
        CONSOLE_MODE, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle, STD_OUTPUT_HANDLE,
        SetConsoleMode,
    };
    // SAFETY: plain console calls on our own standard output handle.
    unsafe {
        let out = GetStdHandle(STD_OUTPUT_HANDLE);
        let mut mode: CONSOLE_MODE = 0;
        GetConsoleMode(out, &mut mode) != 0 && SetConsoleMode(out, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) != 0
    }
}

#[cfg(not(windows))]
fn enable_colors() -> bool {
    false
}

/// (RAM, RAM + archivo de paginación) en GB: lo que Windows deja reservar.
#[cfg(windows)]
fn commit_limit_gb() -> Option<(f64, f64)> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: MEMORYSTATUSEX is a plain C struct; dwLength is set as the API requires.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: `m` is a valid, writable MEMORYSTATUSEX.
    if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
        return None;
    }
    let gb = |b: u64| b as f64 / (1u64 << 30) as f64;
    Some((gb(m.ullTotalPhys), gb(m.ullTotalPageFile)))
}

#[cfg(not(windows))]
fn commit_limit_gb() -> Option<(f64, f64)> {
    None
}

/// Prioridad "por encima de lo normal": Windows le da antes la CPU que a los
/// programas de fondo. Los hilos internos guardan sus prioridades relativas.
#[cfg(windows)]
fn above_normal(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(windows_sys::Win32::System::Threading::ABOVE_NORMAL_PRIORITY_CLASS);
}

#[cfg(not(windows))]
fn above_normal(_: &mut Command) {}

/// Pregunta s/n hasta tener respuesta; si no se puede leer, es no.
fn ask(question: &str) -> bool {
    use std::io::Write;
    loop {
        print!("{question}");
        let _ = std::io::stdout().flush();
        let mut answer = String::new();
        match std::io::stdin().read_line(&mut answer) {
            Ok(0) | Err(_) => return false,
            Ok(_) => {}
        }
        match answer.trim().to_lowercase().as_str() {
            "s" | "si" | "sí" | "y" | "yes" => return true,
            "n" | "no" => return false,
            _ => {}
        }
    }
}

/// Ejecuta un paso; si falla o se corta, avisa y sigue. Devuelve si terminó bien.
fn step(cmd: &mut Command, name: &str) -> bool {
    match cmd.status() {
        Ok(s) if s.success() => true,
        Ok(s) if s.code() == Some(CTRL_C_EXIT) => {
            say(33, &format!("«{name}» saltado con Ctrl+C; sigo."));
            false
        }
        Ok(s) => {
            say(33, &format!("Aviso: «{name}» terminó con error ({}); sigo.", describe_code(s.code())));
            false
        }
        Err(e) => {
            say(33, &format!("Aviso: no se pudo ejecutar «{name}»: {e}; sigo."));
            false
        }
    }
}

fn say(color: u8, msg: &str) {
    if COLORS.load(Ordering::Relaxed) {
        println!("\x1b[{color}m{msg}\x1b[0m");
    } else {
        println!("{msg}");
    }
}

/// Deja la ventana abierta para leer el error si se abrió con doble clic.
fn pause() {
    println!("Pulsa Enter para cerrar...");
    let _ = std::io::stdin().read_line(&mut String::new());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Args {
        parse_args(list.iter().map(|s| s.to_string()))
    }

    #[test]
    fn options_are_read_with_space_or_equals() {
        let a = args(&["--modo", "rapido", "--resolucion=1080", "--calidad", "alta", "--comprobar", "--x"]);
        assert_eq!(a.mode.as_deref(), Some("rapido"));
        assert_eq!(a.resolution.as_deref(), Some("1080"));
        assert_eq!(a.quality.as_deref(), Some("alta"));
        assert!(a.check && !a.prepare && !a.rebuild);
        assert_eq!(a.unknown, ["--x"]);
        // A missing value does not eat the next option.
        let a = args(&["--modo", "--comprobar"]);
        assert_eq!(a.mode, None);
        assert!(a.check);
    }

    #[test]
    fn saved_file_round_trips_and_reads_powershell_output() {
        let saved = Saved {
            game_exe: Some(PathBuf::from(r#"C:\Juegos\a "b"\game_scarlett_master.exe"#)),
            mode: Some(Mode::Rapido),
            shaders_done: Some(r"123-456|C:\Juegos".into()),
        };
        assert_eq!(parse_saved(&saved_text(&saved)), saved);
        // What iniciar_victory.ps1 writes (UTF-8 with BOM, \u0027 for ').
        let ps = "\u{feff}{\n    \"GameExe\":  \"C:\\\\Users\\\\Juan\\u0027s\\\\game_scarlett_master.exe\"\n}";
        let read = parse_saved(ps);
        assert_eq!(read.game_exe, Some(PathBuf::from(r"C:\Users\Juan's\game_scarlett_master.exe")));
        assert_eq!(read.mode, None);
        assert_eq!(parse_saved(""), Saved::default());
        assert_eq!(parse_saved("{ \"GameExe\": \"sin cerrar"), Saved::default());
    }

    #[test]
    fn modes_fall_back_to_safe_and_never_repeat_a_setting() {
        assert_eq!(Mode::Maximo.lower(), Some(Mode::Rapido));
        assert_eq!(Mode::Rapido.lower(), Some(Mode::Seguro));
        assert_eq!(Mode::Seguro.lower(), None);
        for mode in [Mode::Maximo, Mode::Rapido, Mode::Seguro] {
            let s = mode.settings();
            let mut names: Vec<_> = s.iter().map(|(k, _)| *k).collect();
            names.sort();
            names.dedup();
            assert_eq!(names.len(), s.len(), "{mode:?}");
            assert!(s.contains(&("VICTORY_PIPELINE_BOOK", "1")));
            assert_eq!(Mode::parse(mode.key()), Some(mode));
        }
        assert!(Mode::Maximo.settings().contains(&("VICTORY_LEVELS_ON_DEMAND", "1")));
        assert!(!Mode::Rapido.settings().iter().any(|(k, _)| k.starts_with("VICTORY_PORT_")));
        assert!(Mode::Seguro.settings().contains(&("VICTORY_UNDER_WIDE", "0")));
    }

    #[test]
    fn rx_6600_gets_720p_and_low_quality_only_in_maximo() {
        let rx6600 = Some(7.98);
        assert_eq!(resolution(rx6600, None), "1280x720");
        assert_eq!(resolution(Some(12.0), None), "1920x1080");
        assert_eq!(resolution(Some(24.0), None), "2560x1440");
        assert_eq!(resolution(rx6600, Some("1080p")), "1920x1080");
        assert_eq!(quality(Mode::Maximo, rx6600, None), ("baja", Some("0.5")));
        assert_eq!(quality(Mode::Rapido, rx6600, None), ("normal", None));
        assert_eq!(quality(Mode::Seguro, rx6600, Some("baja")).1, None);
        assert_eq!(quality(Mode::Rapido, rx6600, Some("alta")), ("alta", Some("1.0")));
        assert_eq!(render_size("1280x720", Some("0.5")), "640x360");
        assert_eq!(render_size("1920x1080", None), "1280x720");
    }

    #[test]
    fn ctrl_c_is_not_a_failure() {
        assert_eq!(ending(Some(0)), Ending::Fine);
        assert_eq!(ending(Some(0xC000_013A_u32 as i32)), Ending::Stopped);
        assert_eq!(ending(Some(0x887A_0005_u32 as i32)), Ending::Failed);
        assert_eq!(ending(Some(1)), Ending::Failed);
        assert_eq!(ending(None), Ending::Failed);
    }

    #[test]
    fn zen_3_gets_its_own_build_and_prebuilt() {
        let (_, flags) = cpu_flags_for("AMD64 Family 25 Model 33 Stepping 0, AuthenticAMD");
        assert_eq!(flags, "-C target-cpu=znver3 -C codegen-units=1");
        let root = Path::new(r"C:\VIctoria");
        assert_eq!(prebuilt_path(root, &flags), Some(root.join("precompilado").join("victory-znver3.exe")));
        let (_, intel) = cpu_flags_for("Intel64 Family 6 Model 197 Stepping 2, GenuineIntel");
        assert_eq!(intel, "-C target-cpu=native -C codegen-units=1");
        assert_eq!(prebuilt_path(root, &intel), None);
        // Zen 4 (model 97) is not Zen 3.
        assert!(cpu_flags_for("AMD64 Family 25 Model 97 Stepping 2, AuthenticAMD").1.contains("native"));
    }
}
