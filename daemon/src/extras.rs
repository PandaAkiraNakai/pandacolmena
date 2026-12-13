//! Funciones para el celular: historial de sesiones (Claude Code y OpenCode) para reanudarlas,
//! archivos adjuntos (se guardan en la carpeta del agente) y uso (límites de Claude en el tiempo y
//! gasto de OpenCode).

use pandacolmena_proto::{GastoOpenCode, MuestraUso, SesionGuardada, Tipo, Uso};
use serde_json::Value;
use std::io::{BufRead, Write};
use std::path::PathBuf;

fn home() -> String {
    std::env::var("HOME").unwrap_or_default()
}

fn estado_dir() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(home()).join(".local/state"))
        .join("pandacolmena")
}

// ------------------------------------------------------------------ historial

/// Carpeta en que se trabajó una conversación de Claude (el campo `cwd` de sus primeras líneas).
fn carpeta_de(ruta: &std::path::Path) -> Option<String> {
    let f = std::fs::File::open(ruta).ok()?;
    std::io::BufReader::new(f)
        .lines()
        .take(60)
        .map_while(Result::ok)
        .find_map(|l| serde_json::from_str::<Value>(&l).ok()?.get("cwd")?.as_str().map(str::to_string))
}

/// Las conversaciones más recientes de este equipo, para reanudarlas desde el celular.
pub fn historial() -> Vec<SesionGuardada> {
    let mut lista = Vec::new();
    // Claude Code: ~/.claude/projects/<carpeta>/<sesión>.jsonl
    let mut archivos: Vec<(u64, PathBuf)> = Vec::new();
    if let Ok(proyectos) = std::fs::read_dir(format!("{}/.claude/projects", home())) {
        for p in proyectos.flatten() {
            let Ok(it) = std::fs::read_dir(p.path()) else { continue };
            for f in it.flatten() {
                let ruta = f.path();
                if ruta.extension().is_some_and(|e| e == "jsonl") {
                    let fecha = f
                        .metadata()
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    archivos.push((fecha, ruta));
                }
            }
        }
    }
    archivos.sort_by(|a, b| b.0.cmp(&a.0));
    for (fecha, ruta) in archivos.into_iter().take(30) {
        let titulo = crate::agentes::titulo_sesion(&ruta);
        let Some(carpeta) = carpeta_de(&ruta) else { continue };
        if titulo.is_empty() {
            continue;
        }
        lista.push(SesionGuardada {
            herramienta: Tipo::Claude,
            id: ruta.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
            titulo,
            carpeta,
            fecha,
        });
    }
    // OpenCode: su API.
    if let Ok(v) = crate::opencode::sesiones() {
        let l = v.get("data").and_then(Value::as_array).or_else(|| v.as_array()).cloned().unwrap_or_default();
        let mut oc: Vec<SesionGuardada> = l
            .iter()
            .filter_map(|s| {
                Some(SesionGuardada {
                    herramienta: Tipo::OpenCode,
                    id: s.get("id")?.as_str()?.to_string(),
                    titulo: s.get("title").and_then(Value::as_str).unwrap_or("(sin título)").to_string(),
                    carpeta: s.pointer("/location/directory").and_then(Value::as_str).unwrap_or("~").to_string(),
                    fecha: s.pointer("/time/updated").and_then(Value::as_u64).unwrap_or(0) / 1000,
                })
            })
            .collect();
        oc.sort_by(|a, b| b.fecha.cmp(&a.fecha));
        lista.extend(oc.into_iter().take(20));
    }
    lista.sort_by(|a, b| b.fecha.cmp(&a.fecha));
    lista
}

// ------------------------------------------------------------------ adjuntos

fn de_base64(t: &str) -> Option<Vec<u8>> {
    let mut salida = Vec::with_capacity(t.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in t.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b'\n' | b'\r' | b' ' => continue,
            _ => return None,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            salida.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(salida)
}

/// Guarda un archivo que manda el celular en `<carpeta>/.adjuntos-colmena/` (ignorada por git) y
/// devuelve su ruta, para pasársela al agente en el mensaje.
pub fn guardar_adjunto(carpeta: &str, nombre: &str, datos: &str) -> Result<String, String> {
    let bytes = de_base64(datos).ok_or("el archivo llegó dañado")?;
    let dir = PathBuf::from(carpeta).join(".adjuntos-colmena");
    // Un enlace simbólico (p. ej. en un repositorio ajeno) podría mandar los archivos a otro lado.
    if std::fs::symlink_metadata(&dir).is_ok_and(|m| !m.is_dir()) {
        return Err(".adjuntos-colmena no es una carpeta normal".into());
    }
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let gi = dir.join(".gitignore");
    if std::fs::symlink_metadata(&gi).is_err() {
        if let Ok(mut f) = std::fs::OpenOptions::new().write(true).create_new(true).open(&gi) {
            let _ = f.write_all(b"# Adjuntos que mandaste desde el celular a los agentes de PandaColmena.\n*\n");
        }
    }
    let limpio: String = nombre
        .chars()
        .map(|c| if c.is_alphanumeric() || ".-_".contains(c) { c } else { '_' })
        .collect::<String>()
        .trim_start_matches('.')
        .chars()
        .take(80)
        .collect();
    let limpio = if limpio.is_empty() { "archivo".to_string() } else { limpio };
    let fecha = std::process::Command::new("date")
        .arg("+%Y%m%d-%H%M%S")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    // Archivo nuevo (nunca uno existente ni un enlace): si el nombre choca, se le agrega un número.
    for n in 0..100 {
        let ruta = if n == 0 { dir.join(format!("{fecha}-{limpio}")) } else { dir.join(format!("{fecha}-{n}-{limpio}")) };
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&ruta) {
            Ok(mut f) => {
                f.write_all(&bytes).map_err(|e| e.to_string())?;
                return Ok(ruta.to_string_lossy().to_string());
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("demasiados archivos con el mismo nombre".into())
}

// ------------------------------------------------------------------ uso

fn archivo_uso() -> PathBuf {
    estado_dir().join("uso.jsonl")
}

/// Anota cómo van los límites de Claude (de la statusline). Solo si cambió o pasaron 10 minutos.
pub fn registrar_uso(u: &Uso) {
    use std::sync::Mutex;
    static ULTIMA: Mutex<Option<(u64, i64, i64)>> = Mutex::new(None);
    if u.cinco_h_pct.is_none() && u.siete_d_pct.is_none() {
        return;
    }
    let ahora = pandacolmena_proto::ahora();
    let clave = (u.cinco_h_pct.map_or(-1, |p| p.round() as i64), u.siete_d_pct.map_or(-1, |p| p.round() as i64));
    {
        let mut g = ULTIMA.lock().unwrap();
        if let Some((t, a, b)) = *g {
            if (a, b) == clave && ahora < t + 600 {
                return;
            }
        }
        *g = Some((ahora, clave.0, clave.1));
    }
    let m = MuestraUso {
        t: ahora,
        cinco_h: u.cinco_h_pct,
        siete_d: u.siete_d_pct,
        cinco_h_renueva: u.cinco_h_renueva,
        siete_d_renueva: u.siete_d_renueva,
    };
    let _ = std::fs::create_dir_all(estado_dir());
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(archivo_uso()) {
        if let Ok(t) = serde_json::to_string(&m) {
            let _ = writeln!(f, "{t}");
        }
    }
}

/// Muestras de los últimos 7 días (y el archivo se recorta a eso).
pub fn muestras_uso() -> Vec<MuestraUso> {
    let desde = pandacolmena_proto::ahora().saturating_sub(7 * 86400);
    let texto = std::fs::read_to_string(archivo_uso()).unwrap_or_default();
    let todas: Vec<MuestraUso> = texto.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let recientes: Vec<MuestraUso> = todas.iter().filter(|m| m.t >= desde).cloned().collect();
    if recientes.len() + 200 < todas.len() {
        let t: String = recientes.iter().filter_map(|m| serde_json::to_string(m).ok()).map(|l| l + "\n").collect();
        let _ = std::fs::write(archivo_uso(), t);
    }
    recientes
}

/// Gasto en OpenCode (suma del costo de las sesiones creadas hoy, en 7 y en 30 días).
pub fn gasto_opencode() -> GastoOpenCode {
    let mut g = GastoOpenCode::default();
    let Ok(v) = crate::opencode::sesiones() else { return g };
    let ahora = pandacolmena_proto::ahora();
    let medianoche = {
        let o = std::process::Command::new("date").args(["-d", "today 00:00", "+%s"]).output();
        o.ok().and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<u64>().ok()).unwrap_or(ahora - ahora % 86400)
    };
    let l = v.get("data").and_then(Value::as_array).or_else(|| v.as_array()).cloned().unwrap_or_default();
    for s in &l {
        let costo = s.get("cost").and_then(Value::as_f64).unwrap_or(0.0);
        let t = s.pointer("/time/created").and_then(Value::as_u64).unwrap_or(0) / 1000;
        if t >= medianoche {
            g.hoy += costo;
        }
        if t + 7 * 86400 >= ahora {
            g.semana += costo;
        }
        if t + 30 * 86400 >= ahora {
            g.mes += costo;
        }
    }
    g.disponible = true;
    g
}
