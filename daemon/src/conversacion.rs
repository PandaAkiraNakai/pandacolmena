//! La conversación de un agente como mensajes (para la vista de chat del celular): así el celular
//! no se engancha a la terminal y nunca cambia su tamaño. Claude Code: se lee su archivo
//! `~/.claude/projects/<carpeta>/<sesión>.jsonl` a medida que crece. OpenCode: su API
//! (`/api/session/<id>/message`). Se manda todo al suscribirse y después, cada segundo, solo lo
//! que cambió: `Servidor::Conversacion { desde, mensajes }` = reemplaza desde ese índice.

use crate::Compartido;
use pandacolmena_proto::{self as proto, Estado, Mensaje, Servidor, Tipo};
use serde_json::Value;
use std::io::{Read, Seek, SeekFrom};
use std::thread;
use std::time::Duration;

const MAX_TEXTO: usize = 6000;

pub fn suscribir(daemon: &Compartido, conexion: u64, id: u32) {
    // Cada suscripción tiene su número: si se pide de nuevo, la anterior se detiene sola y esta
    // empieza desde cero (manda la conversación completa y la pantalla).
    static SIGUIENTE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let mia = SIGUIENTE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    daemon.lock().unwrap().conversaciones.insert((conexion, id), mia);
    let d = daemon.clone();
    thread::spawn(move || {
        let mut enviados: Vec<Mensaje> = Vec::new();
        let mut primera = true;
        let mut adopcion_revisada = false;
        let mut pantalla_enviada = String::new();
        let mut claude = LectorClaude::default();
        loop {
            let info = {
                let g = d.lock().unwrap();
                if g.conversaciones.get(&(conexion, id)) != Some(&mia) || !g.conectada(conexion) {
                    return;
                }
                g.agentes.get(&id).map(|a| {
                    // La pantalla solo cuando el agente pide algo en su terminal (o recién arranca:
                    // Claude pregunta si confías en la carpeta antes de empezar).
                    // «Iniciando» solo en Claude: ahí pregunta si confías en la carpeta.
                    let pide = matches!(a.info.estado, Estado::Permiso | Estado::Pregunta)
                        || (a.info.estado == Estado::Iniciando && a.info.tipo == Tipo::Claude);
                    let pantalla = if pide { g.pantalla_de(id).unwrap_or_default() } else { String::new() };
                    (a.info.tipo, a.info.sesion.clone(), g.transcripcion_de(id), pantalla)
                })
            };
            let Some((tipo, sesion, ruta, pantalla)) = info else {
                d.lock().unwrap().conversaciones.retain(|k, v| !(*k == (conexion, id) && *v == mia));
                return;
            };
            let mensajes = match (tipo, sesion) {
                (Tipo::Claude, Some(_)) => ruta.map(|r| claude.leer(&r)).unwrap_or_default(),
                (Tipo::OpenCode, Some(s)) => crate::opencode::mensajes(&s).map(|v| de_opencode(&v)).unwrap_or_default(),
                _ => Vec::new(),
            };
            // OpenCode sin mensajes: quizá su interfaz usa otra sesión (se adopta una vez).
            if mensajes.is_empty() && tipo == Tipo::OpenCode && !adopcion_revisada {
                adopcion_revisada = true;
                if crate::opencode::adoptar(&d, id) {
                    continue;
                }
            }
            // Desde dónde cambió (el último mensaje puede seguir creciendo mientras el agente escribe).
            let desde = enviados.iter().zip(&mensajes).take_while(|(a, b)| a == b).count();
            if primera || desde < mensajes.len() || mensajes.len() < enviados.len() {
                primera = false;
                // En partes de ~1 MB: una conversación larga no pasa del tamaño máximo de una trama.
                let mut ini = desde;
                let mut parte: Vec<Mensaje> = Vec::new();
                let mut bytes = 0usize;
                for (i, m) in mensajes.iter().enumerate().skip(desde) {
                    bytes += m.texto.len() + 40;
                    parte.push(m.clone());
                    if bytes > 1_000_000 || i + 1 == mensajes.len() {
                        let t = proto::trama_json(&Servidor::Conversacion { id, desde: ini, mensajes: std::mem::take(&mut parte) });
                        d.lock().unwrap().enviar(conexion, t);
                        ini = i + 1;
                        bytes = 0;
                    }
                }
                if desde >= mensajes.len() {
                    let t = proto::trama_json(&Servidor::Conversacion { id, desde, mensajes: Vec::new() });
                    d.lock().unwrap().enviar(conexion, t);
                }
                enviados = mensajes;
            }
            if pantalla != pantalla_enviada {
                let t = proto::trama_json(&Servidor::Pantalla { id, texto: pantalla.clone() });
                d.lock().unwrap().enviar(conexion, t);
                pantalla_enviada = pantalla;
            }
            thread::sleep(Duration::from_millis(700));
        }
    });
}

pub fn soltar(daemon: &Compartido, conexion: u64, id: u32) {
    daemon.lock().unwrap().conversaciones.remove(&(conexion, id));
}

fn recortar(t: &str) -> String {
    let t = t.trim();
    if t.chars().count() <= MAX_TEXTO {
        return t.to_string();
    }
    let mut s: String = t.chars().take(MAX_TEXTO).collect();
    s.push_str("\n…");
    s
}

fn texto(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

/// Una línea corta para una llamada a herramienta: «Bash: comando», «Edit: archivo»…
fn herramienta(nombre: &str, entrada: &Value) -> Mensaje {
    let detalle = ["command", "file_path", "filePath", "path", "pattern", "url", "query", "description", "prompt"]
        .iter()
        .find_map(|k| entrada.get(*k).and_then(Value::as_str))
        .unwrap_or("");
    let detalle: String = detalle.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(160).collect();
    let texto = if detalle.is_empty() { nombre.to_string() } else { format!("{nombre}: {detalle}") };
    Mensaje { rol: "herramienta".into(), texto }
}

/// Lee el `.jsonl` de Claude Code de a poco (solo lo nuevo en cada vuelta).
#[derive(Default)]
struct LectorClaude {
    ruta: String,
    leido: u64,
    resto: Vec<u8>,
    mensajes: Vec<Mensaje>,
}

impl LectorClaude {
    fn leer(&mut self, ruta: &str) -> Vec<Mensaje> {
        if ruta != self.ruta {
            *self = LectorClaude { ruta: ruta.to_string(), ..Default::default() };
        }
        let Ok(mut f) = std::fs::File::open(ruta) else { return self.mensajes.clone() };
        let largo = f.metadata().map(|m| m.len()).unwrap_or(0);
        if largo < self.leido {
            *self = LectorClaude { ruta: ruta.to_string(), ..Default::default() };
        }
        if largo > self.leido && f.seek(SeekFrom::Start(self.leido)).is_ok() {
            let mut nuevo = Vec::new();
            if f.take(largo - self.leido).read_to_end(&mut nuevo).is_ok() {
                self.leido = largo;
                self.resto.extend_from_slice(&nuevo);
                let fin = self.resto.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
                let completas: Vec<u8> = self.resto.drain(..fin).collect();
                for linea in completas.split(|&b| b == b'\n') {
                    if let Ok(v) = serde_json::from_slice::<Value>(linea) {
                        de_claude(&v, &mut self.mensajes);
                    }
                }
            }
        }
        self.mensajes.clone()
    }
}

/// Lo que dice el usuario de verdad (no avisos del sistema ni salidas de comandos).
fn texto_de_usuario(t: &str) -> Option<String> {
    let t = t.trim();
    if t.is_empty() || t.starts_with("[Request interrupted") {
        return None;
    }
    if let Some(i) = t.find("<command-name>") {
        let nombre = t[i + 14..].split("</command-name>").next().unwrap_or("").trim();
        let args = t.split("<command-args>").nth(1).and_then(|r| r.split("</command-args>").next()).unwrap_or("").trim();
        return Some(format!("{nombre} {args}").trim().to_string());
    }
    if t.starts_with('<') {
        return None;
    }
    // Avisos del sistema pegados al final del mensaje.
    let limpio = t.split("<system-reminder>").next().unwrap_or(t).trim();
    (!limpio.is_empty()).then(|| recortar(limpio))
}

fn de_claude(v: &Value, salida: &mut Vec<Mensaje>) {
    if v.get("isSidechain").and_then(Value::as_bool).unwrap_or(false) || v.get("isMeta").and_then(Value::as_bool).unwrap_or(false) {
        return;
    }
    let contenido = v.pointer("/message/content");
    match v.get("type").and_then(Value::as_str) {
        Some("user") => {
            let partes: Vec<String> = match contenido {
                Some(Value::String(s)) => texto_de_usuario(s).into_iter().collect(),
                Some(Value::Array(l)) => l
                    .iter()
                    .filter_map(|b| match b.get("type").and_then(Value::as_str) {
                        Some("text") => texto_de_usuario(&texto(b, "text")),
                        Some("image") => Some("[imagen]".into()),
                        _ => None,
                    })
                    .collect(),
                _ => Vec::new(),
            };
            if !partes.is_empty() {
                salida.push(Mensaje { rol: "usuario".into(), texto: partes.join("\n") });
            }
        }
        Some("assistant") => {
            for b in contenido.and_then(Value::as_array).into_iter().flatten() {
                match b.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        let t = texto(b, "text");
                        if !t.trim().is_empty() {
                            salida.push(Mensaje { rol: "asistente".into(), texto: recortar(&t) });
                        }
                    }
                    Some("tool_use") => salida.push(herramienta(&texto(b, "name"), b.get("input").unwrap_or(&Value::Null))),
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

/// OpenCode los entrega del más nuevo al más antiguo.
fn de_opencode(v: &Value) -> Vec<Mensaje> {
    let lista = v.get("data").and_then(Value::as_array).or_else(|| v.as_array()).cloned().unwrap_or_default();
    let mut salida = Vec::new();
    for m in lista.iter().rev() {
        match m.get("type").and_then(Value::as_str) {
            Some("user") => {
                let t = texto(m, "text");
                if !t.trim().is_empty() {
                    salida.push(Mensaje { rol: "usuario".into(), texto: recortar(&t) });
                }
            }
            Some("assistant") => {
                for p in m.get("content").and_then(Value::as_array).into_iter().flatten() {
                    match p.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            let t = texto(p, "text");
                            if !t.trim().is_empty() {
                                salida.push(Mensaje { rol: "asistente".into(), texto: recortar(&t) });
                            }
                        }
                        Some("tool") | Some("tool-call") | Some("tool_use") => {
                            let nombre = ["tool", "name", "toolName"].iter().map(|k| texto(p, k)).find(|n| !n.is_empty()).unwrap_or_else(|| "herramienta".into());
                            let entrada = p.pointer("/state/input").or_else(|| p.get("input")).unwrap_or(&Value::Null);
                            salida.push(herramienta(&nombre, entrada));
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    salida
}
