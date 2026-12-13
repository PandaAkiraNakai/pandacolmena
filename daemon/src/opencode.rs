//! Integración con el servicio de fondo de OpenCode (`opencode serve --service`).
//!
//! Escucha `/api/event` (SSE) y traduce los eventos al estado de los agentes de OpenCode que lanzó
//! PandaColmena: cada uno corre `opencode --session <id elegido por PandaColmena>`, así que la sesión raíz
//! identifica al agente; las sesiones hijas son sus subagentes. También responde permisos y fija
//! el modelo de una sesión nueva.

use crate::Compartido;
use pandacolmena_proto::{Estado, Permiso, Subagente};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::Duration;

#[derive(Clone, Default)]
struct InfoSesion {
    padre: Option<String>,
    titulo: String,
    agente: String,
}

fn cache() -> &'static Mutex<HashMap<String, InfoSesion>> {
    static C: OnceLock<Mutex<HashMap<String, InfoSesion>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

/// URL y cabecera de autorización del servicio (cambian si el servicio se reinicia).
fn servicio() -> Result<(String, String), String> {
    let home = std::env::var("HOME").map_err(|e| e.to_string())?;
    let ruta = format!("{home}/.local/state/opencode/service.json");
    let txt = std::fs::read_to_string(&ruta).map_err(|e| format!("{ruta}: {e}"))?;
    let v: Value = serde_json::from_str(&txt).map_err(|e| e.to_string())?;
    let url = v["url"].as_str().ok_or("service.json sin url")?.trim_end_matches('/').to_string();
    let clave = v["password"].as_str().unwrap_or_default();
    Ok((url, format!("Basic {}", base64(format!("opencode:{clave}").as_bytes()))))
}

fn base64(datos: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(datos.len().div_ceil(3) * 4);
    for c in datos.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                s.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

fn post(ruta: &str, cuerpo: Value) -> Result<(), String> {
    let (url, auth) = servicio()?;
    ureq::post(&format!("{url}{ruta}"))
        .header("Authorization", &auth)
        .header("Content-Type", "application/json")
        .send(cuerpo.to_string())
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn get(ruta: &str) -> Result<Value, String> {
    let (url, auth) = servicio()?;
    let mut r = ureq::get(&format!("{url}{ruta}"))
        .header("Authorization", &auth)
        .call()
        .map_err(|e| e.to_string())?;
    let txt = r.body_mut().read_to_string().map_err(|e| e.to_string())?;
    serde_json::from_str(&txt).map_err(|e| e.to_string())
}

/// Todas las sesiones de OpenCode de este equipo.
pub fn sesiones() -> Result<Value, String> {
    get("/api/session")
}

/// Ids de los permisos que esperan respuesta en una sesión.
pub fn permisos_pendientes(sesion: &str) -> Vec<String> {
    let Ok(v) = get(&format!("/api/session/{sesion}/permission")) else { return Vec::new() };
    let lista = v.get("data").and_then(Value::as_array).or_else(|| v.as_array()).cloned().unwrap_or_default();
    lista.iter().filter_map(|p| p.get("id").and_then(Value::as_str).map(str::to_string)).collect()
}

/// Mensajes de una sesión (del más nuevo al más antiguo).
pub fn mensajes(sesion: &str) -> Result<Value, String> {
    get(&format!("/api/session/{sesion}/message"))
}

pub fn responder(sesion: &str, permiso: &str, decision: &str) -> Result<(), String> {
    post(
        &format!("/api/session/{sesion}/permission/{permiso}/reply"),
        json!({ "decision": decision }),
    )
}

/// Crea la sesión con su carpeta y modelo ("proveedor/modelo") antes de abrir la interfaz, para
/// que la primera tarea ya corra con ese modelo. Si falla, la interfaz la crea igual al abrir.
pub fn crear_sesion(sesion: &str, carpeta: &str, modelo: &str) -> Result<(), String> {
    let mut cuerpo = json!({ "id": sesion, "location": { "directory": carpeta } });
    if let Some((proveedor, id)) = modelo.split_once('/') {
        cuerpo["model"] = json!({ "id": id, "providerID": proveedor });
    }
    post("/api/session", cuerpo)
}

/// Fija el modelo ("proveedor/modelo") cuando la sesión ya existe (la crea la interfaz al abrir).
pub fn fijar_modelo_luego(sesion: String, modelo: String) {
    thread::spawn(move || {
        let Some((proveedor, id)) = modelo.split_once('/') else { return };
        for _ in 0..20 {
            thread::sleep(Duration::from_millis(1500));
            let r = post(
                &format!("/api/session/{sesion}/model"),
                json!({ "model": { "id": id, "providerID": proveedor } }),
            );
            if r.is_ok() {
                return;
            }
        }
        eprintln!("pandacolmenad: no se pudo fijar el modelo {modelo} en {sesion}");
    });
}

/// Datos de una sesión (padre, título, agente), con caché.
fn info(sesion: &str) -> InfoSesion {
    if let Some(i) = cache().lock().unwrap().get(sesion) {
        return i.clone();
    }
    // Un error de la API no se guarda: se vuelve a preguntar la próxima vez.
    let Ok(v) = get(&format!("/api/session/{sesion}")) else { return InfoSesion::default() };
    let i = Some(v)
        .map(|v| {
            let s = v.get("data").unwrap_or(&v);
            InfoSesion {
                padre: s.get("parentID").and_then(Value::as_str).map(str::to_string),
                titulo: s.get("title").and_then(Value::as_str).unwrap_or_default().to_string(),
                agente: s.get("agent").and_then(Value::as_str).unwrap_or_default().to_string(),
            }
        })
        .unwrap_or_default();
    cache().lock().unwrap().insert(sesion.to_string(), i.clone());
    i
}

/// Sesiones sin dueño que ya se revisaron (para no consultar la API en cada evento).
fn revisadas() -> &'static Mutex<HashMap<String, std::time::Instant>> {
    static R: std::sync::OnceLock<Mutex<HashMap<String, std::time::Instant>>> = std::sync::OnceLock::new();
    R.get_or_init(|| Mutex::new(HashMap::new()))
}

/// La lista de una respuesta de la API (viene en `data` o como arreglo directo).
pub fn lista(v: &Value) -> Vec<Value> {
    v.get("data").and_then(Value::as_array).or_else(|| v.as_array()).cloned().unwrap_or_default()
}

/// La interfaz de OpenCode a veces abre una sesión nueva en vez de usar la que creó PandaColmena
/// (que queda vacía). Si la del agente sigue vacía, adopta la sesión principal más reciente que
/// OpenCode abrió en su carpeta después de lanzarlo y que no es de otro agente.
pub fn adoptar(daemon: &Compartido, id: u32) -> bool {
    // Solo agentes que lanzó este daemon (de uno restaurado no se sabe qué sesión abrió).
    let (sesion, carpeta, lanzado) = {
        let d = daemon.lock().unwrap();
        let Some(a) = d.agentes.get(&id) else { return false };
        if a.info.tipo != pandacolmena_proto::Tipo::OpenCode || a.info.externo {
            return false;
        }
        let Some(l) = a.lanzado else { return false };
        (a.info.sesion.clone(), a.info.carpeta.clone(), l)
    };
    if let Some(s) = &sesion {
        let vacia = mensajes(s).map(|v| lista(&v).is_empty()).unwrap_or(false);
        if !vacia {
            return false;
        }
    }
    let Ok(v) = get("/api/session") else { return false };
    let todas = lista(&v);
    let candidata = todas
        .iter()
        .filter(|s| s.get("parentID").and_then(Value::as_str).is_none())
        .filter(|s| s.pointer("/location/directory").and_then(Value::as_str) == Some(carpeta.as_str()))
        .filter(|s| s.pointer("/time/created").and_then(Value::as_u64).unwrap_or(0) + 5000 >= lanzado * 1000)
        .filter_map(|s| s.get("id").and_then(Value::as_str).map(|i| (i.to_string(), s.pointer("/time/updated").and_then(Value::as_u64).unwrap_or(0))))
        .filter(|(i, _)| Some(i) != sesion.as_ref())
        .filter(|(i, _)| daemon.lock().unwrap().agente_de_sesion(i).is_none())
        .filter(|(i, _)| mensajes(i).map(|v| !lista(&v).is_empty()).unwrap_or(false))
        .max_by_key(|(_, t)| *t);
    let Some((nueva, _)) = candidata else { return false };
    let mut d = daemon.lock().unwrap();
    if let Some(a) = d.info_mut(id) {
        eprintln!("pandacolmenad: el agente {id} sigue la sesión {nueva} (la suya estaba vacía)");
        a.sesion = Some(nueva);
    }
    d.difundir();
    true
}

/// Agente de PandaColmena dueño de la sesión: `(id, es_la_raíz)`.
fn duenio(daemon: &Compartido, sesion: &str) -> Option<(u32, bool)> {
    if let Some(id) = daemon.lock().unwrap().agente_de_sesion(sesion) {
        return Some((id, true));
    }
    // Sesión principal sin dueño: puede ser la que abrió la interfaz de un agente en vez de la suya.
    let reciente = revisadas().lock().unwrap().get(sesion).is_some_and(|t| t.elapsed() < Duration::from_secs(30));
    if info(sesion).padre.is_none() && !reciente {
        revisadas().lock().unwrap().insert(sesion.to_string(), std::time::Instant::now());
        // El lanzado más recientemente primero (el más probable dueño de una sesión nueva).
        let mut candidatos: Vec<(u64, u32)> = {
            let d = daemon.lock().unwrap();
            d.agentes
                .values()
                .filter(|a| a.info.tipo == pandacolmena_proto::Tipo::OpenCode && !a.info.externo)
                .filter_map(|a| a.lanzado.map(|l| (l, a.info.id)))
                .collect()
        };
        candidatos.sort_by(|a, b| b.cmp(a));
        let candidatos: Vec<u32> = candidatos.into_iter().map(|(_, i)| i).collect();
        for id in candidatos {
            if adoptar(daemon, id) {
                if let Some(id) = daemon.lock().unwrap().agente_de_sesion(sesion) {
                    return Some((id, true));
                }
            }
        }
        // Puede que todavía no tuviera mensajes: se vuelve a revisar pasados 30 s.
    }
    let mut actual = sesion.to_string();
    for _ in 0..6 {
        let padre = info(&actual).padre?;
        if let Some(id) = daemon.lock().unwrap().agente_de_sesion(&padre) {
            return Some((id, false));
        }
        actual = padre;
    }
    None
}

pub fn vigilar(daemon: Compartido) {
    thread::spawn(move || {
        loop {
            if let Err(e) = escuchar(&daemon) {
                // Sin servicio de OpenCode no pasa nada: se reintenta en silencio.
                let _ = e;
            }
            thread::sleep(Duration::from_secs(5));
        }
    });
}

fn escuchar(daemon: &Compartido) -> Result<(), String> {
    let (url, auth) = servicio()?;
    let r = ureq::get(&format!("{url}/api/event"))
        .header("Authorization", &auth)
        .call()
        .map_err(|e| e.to_string())?;
    let lector = BufReader::new(r.into_body().into_reader());
    for linea in lector.lines() {
        let linea = linea.map_err(|e| e.to_string())?;
        if let Some(j) = linea.strip_prefix("data:") {
            if let Ok(v) = serde_json::from_str::<Value>(j.trim_start()) {
                evento(daemon, &v);
            }
        }
    }
    Ok(())
}

fn evento(daemon: &Compartido, v: &Value) {
    let tipo = v["type"].as_str().unwrap_or_default();
    let data = &v["data"];
    // Se anota el padre de cada sesión nueva apenas se crea (para no consultarlo después).
    if tipo == "session.created" {
        let sid = data["sessionID"].as_str().or(data["id"].as_str()).unwrap_or_default();
        let s = data.get("info").or(data.get("session")).unwrap_or(data);
        if !sid.is_empty() {
            cache().lock().unwrap().insert(
                sid.to_string(),
                InfoSesion {
                    padre: s["parentID"].as_str().map(str::to_string),
                    titulo: s["title"].as_str().unwrap_or_default().to_string(),
                    agente: s["agent"].as_str().unwrap_or_default().to_string(),
                },
            );
        }
        return;
    }
    let interesa = tipo.starts_with("session.execution.")
        || tipo.starts_with("permission.")
        || tipo.starts_with("form.")
        || tipo == "session.model.selected"
        || tipo == "session.renamed";
    if !interesa {
        return;
    }
    // En form.* la sesión viene dentro de data.form.
    let Some(sid) = data["sessionID"].as_str().or(data["form"]["sessionID"].as_str()) else { return };
    let Some((id, raiz)) = duenio(daemon, sid) else { return };

    let mut d = daemon.lock().unwrap();
    let mut nuevo = None;
    match tipo {
        "session.execution.started" if raiz => {
            if let Some(a) = d.info_mut(id) {
                a.turnos += 1;
                a.turno_desde = Some(pandacolmena_proto::ahora());
            }
            nuevo = Some(Estado::Trabajando);
        }
        "session.execution.started" => {
            let i = info(sid);
            if let Some(a) = d.info_mut(id) {
                a.subagentes.retain(|s| s.id != sid);
                a.subagentes.push(Subagente {
                    id: sid.to_string(),
                    tipo: if i.agente.is_empty() { "subagente".into() } else { i.agente },
                    descripcion: i.titulo,
                    activo: true,
                });
            }
        }
        "session.execution.succeeded" | "session.execution.failed" | "session.execution.interrupted" => {
            if raiz {
                if tipo == "session.execution.failed" {
                    let n = d.info_mut(id).map(|a| a.nombre.clone()).unwrap_or_default();
                    d.avisar(id, format!("{n} falló"), String::new());
                }
                if let Some(a) = d.info_mut(id) {
                    for s in a.subagentes.iter_mut() {
                        s.activo = false;
                    }
                }
                nuevo = Some(Estado::Listo);
            } else if let Some(a) = d.info_mut(id) {
                if let Some(s) = a.subagentes.iter_mut().find(|s| s.id == sid) {
                    s.activo = false;
                }
            }
        }
        "permission.asked" => {
            let recursos: Vec<&str> =
                data["resources"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
            if let Some(a) = d.info_mut(id) {
                a.permiso = Some(Permiso {
                    id: data["id"].as_str().map(str::to_string),
                    sesion: Some(sid.to_string()),
                    accion: data["action"].as_str().unwrap_or("permiso").to_string(),
                    detalle: recursos.join(" ").chars().take(160).collect(),
                });
            }
            nuevo = Some(Estado::Permiso);
        }
        "permission.replied" => nuevo = Some(Estado::Trabajando),
        "form.created" => nuevo = Some(Estado::Pregunta),
        "form.replied" | "form.cancelled" => nuevo = Some(Estado::Trabajando),
        "session.renamed" if raiz => {
            if let (Some(a), Some(t)) = (d.info_mut(id), data["title"].as_str()) {
                a.titulo = Some(t.to_string());
            }
        }
        "session.model.selected" if raiz => {
            let m = data["model"]["id"]
                .as_str()
                .map(|m| match data["model"]["providerID"].as_str() {
                    Some(p) => format!("{p}/{m}"),
                    None => m.to_string(),
                })
                .or(data["modelID"].as_str().map(str::to_string));
            if let (Some(a), Some(m)) = (d.info_mut(id), m) {
                a.modelo = Some(m);
            }
        }
        _ => {}
    }
    if let Some(e) = nuevo {
        d.cambiar_estado(id, e);
    }
    d.difundir();
}
