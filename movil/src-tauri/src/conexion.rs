//! Conexiones con los daemons de tus computadores: SSH por Tailscale (Tailscale SSH autoriza al
//! celular por la ACL del tailnet, sin claves), `pandacolmenad puente` y el protocolo de tramas de
//! `pandacolmena-proto`. Cada equipo tiene su tarea que se reconecta sola.
//!
//! Hacia la interfaz: eventos `pc-conexion` {m, estado, texto}, `pc-mensaje` {m, msg} y
//! `pc-datos` {m, id, d (base64)}. Desde la interfaz: `enviar` (un mensaje del protocolo en JSON)
//! y `datos` (lo que escribes en la terminal de un agente).

use base64::Engine;
use pandacolmena_proto::{self as proto, Cliente};
use russh::client;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_notification::NotificationExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

/// En la laptop `~/.local/bin` no está en el PATH: ruta completa (la expande la shell remota).
const PUENTE: &str = "$HOME/.local/bin/pandacolmenad puente";

#[derive(Default)]
pub struct Estado {
    salidas: Mutex<Vec<mpsc::UnboundedSender<Vec<u8>>>>,
    /// Si cada equipo está conectado ahora: sin conexión no se encola nada (se avisa al tiro).
    conectadas: Mutex<Vec<Arc<AtomicBool>>>,
    /// Sube al reconfigurar los equipos: las tareas viejas se detienen solas.
    generacion: Arc<AtomicU64>,
    /// La app está en pantalla: los avisos se ven en ella, sin notificación de Android.
    visible: Arc<AtomicBool>,
}

#[derive(Deserialize)]
pub struct Equipo {
    pub nombre: String,
    pub host: String,
    /// Usuario del equipo (Tailscale SSH lo autoriza según la ACL del tailnet).
    pub usuario: String,
}

#[tauri::command]
pub fn conectar(app: AppHandle, estado: State<Estado>, equipos: Vec<Equipo>) {
    let generacion = estado.generacion.fetch_add(1, Ordering::SeqCst) + 1;
    let mut salidas = estado.salidas.lock().unwrap();
    let mut conectadas = estado.conectadas.lock().unwrap();
    salidas.clear();
    conectadas.clear();
    for (m, eq) in equipos.into_iter().enumerate() {
        let (tx, rx) = mpsc::unbounded_channel();
        salidas.push(tx);
        let conectada = Arc::new(AtomicBool::new(false));
        conectadas.push(conectada.clone());
        let (app, gen, visible) = (app.clone(), estado.generacion.clone(), estado.visible.clone());
        tauri::async_runtime::spawn(async move {
            mantener(app, m, eq, rx, gen, generacion, visible, conectada).await;
        });
    }
}

/// Un mensaje del protocolo (se valida contra `Cliente` antes de mandarlo).
#[tauri::command]
pub fn enviar(estado: State<Estado>, m: usize, mensaje: Value) -> Result<(), String> {
    let c: Cliente = serde_json::from_value(mensaje).map_err(|e| format!("mensaje inválido: {e}"))?;
    mandar(&estado, m, proto::trama_json(&c))
}

/// Lo que escribes en la terminal de un agente (base64).
#[tauri::command]
pub fn datos(estado: State<Estado>, m: usize, id: u32, d: String) -> Result<(), String> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(d).map_err(|e| e.to_string())?;
    mandar(&estado, m, proto::trama_datos(id, &bytes))
}

#[tauri::command]
pub fn visible(estado: State<Estado>, v: bool) {
    estado.visible.store(v, Ordering::SeqCst);
}

fn mandar(estado: &Estado, m: usize, trama: Vec<u8>) -> Result<(), String> {
    // Sin conexión falla al momento: nada queda en cola para entregarse minutos después.
    let viva = estado.conectadas.lock().unwrap().get(m).is_some_and(|c| c.load(Ordering::SeqCst));
    if !viva {
        return Err("sin conexión con ese equipo".into());
    }
    let s = estado.salidas.lock().unwrap();
    let tx = s.get(m).ok_or("equipo desconocido")?;
    tx.send(trama).map_err(|_| "sin conexión".to_string())
}

/// Conecta y reconecta (con espera creciente) mientras esta configuración siga vigente.
async fn mantener(
    app: AppHandle,
    m: usize,
    eq: Equipo,
    mut rx: mpsc::UnboundedReceiver<Vec<u8>>,
    gen: Arc<AtomicU64>,
    mia: u64,
    visible: Arc<AtomicBool>,
    conectada: Arc<AtomicBool>,
) {
    let mut espera = 2u64;
    while gen.load(Ordering::SeqCst) == mia {
        let _ = app.emit("pc-conexion", json!({ "m": m, "estado": "conectando", "texto": eq.host }));
        let r = sesion(&app, m, &eq, &mut rx, &gen, mia, &visible, &conectada).await;
        // Si llegó a conectarse, la próxima espera vuelve a ser corta.
        if conectada.swap(false, Ordering::SeqCst) {
            espera = 2;
        }
        if gen.load(Ordering::SeqCst) != mia {
            return;
        }
        let texto = match r {
            Ok(()) => "se cortó la conexión".to_string(),
            Err(e) => e,
        };
        crate::registrar(&format!("{}: {texto}", eq.nombre));
        let _ = app.emit("pc-conexion", json!({ "m": m, "estado": "caida", "texto": texto }));
        // Lo que se intentó mandar sin conexión se descarta.
        while rx.try_recv().is_ok() {}
        tokio::time::sleep(Duration::from_secs(espera)).await;
        espera = (espera * 2).min(30);
    }
}

struct Manejador {
    host: String,
    conocidas: PathBuf,
}

impl client::Handler for Manejador {
    type Error = russh::Error;

    /// Confianza en el primer uso: se guarda la huella de cada equipo y después debe coincidir.
    /// (Un candado evita que dos equipos que conectan a la vez se pisen el archivo.)
    async fn check_server_key(&mut self, clave: &russh::keys::PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        static CANDADO: Mutex<()> = Mutex::new(());
        let _g = CANDADO.lock().unwrap();
        let huella = match clave {
            russh::keys::PublicKeyOrCertificate::PublicKey { key, .. } => key.fingerprint(Default::default()).to_string(),
            russh::keys::PublicKeyOrCertificate::Certificate(c) => c.public_key().fingerprint(Default::default()).to_string(),
        };
        let lineas = std::fs::read_to_string(&self.conocidas).unwrap_or_default();
        let guardada = lineas.lines().find_map(|l| l.strip_prefix(&format!("{} ", self.host)).map(str::to_string));
        match guardada {
            Some(h) => Ok(h == huella),
            None => {
                if let Some(d) = self.conocidas.parent() {
                    let _ = std::fs::create_dir_all(d);
                }
                use std::io::Write;
                if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&self.conocidas) {
                    let _ = writeln!(f, "{} {huella}", self.host);
                }
                Ok(true)
            }
        }
    }
}

async fn sesion(
    app: &AppHandle,
    m: usize,
    eq: &Equipo,
    rx: &mut mpsc::UnboundedReceiver<Vec<u8>>,
    gen: &AtomicU64,
    mia: u64,
    visible: &AtomicBool,
    conectada: &AtomicBool,
) -> Result<(), String> {
    let conocidas = app.path().app_data_dir().map_err(|e| e.to_string())?.join("equipos_conocidos");
    let cfg = Arc::new(client::Config {
        keepalive_interval: Some(Duration::from_secs(20)),
        keepalive_max: 3,
        ..Default::default()
    });
    let manejador = Manejador { host: eq.host.clone(), conocidas };
    let conectar = client::connect(cfg, (eq.host.as_str(), 22), manejador);
    let mut s = tokio::time::timeout(Duration::from_secs(12), conectar)
        .await
        .map_err(|_| "no responde (¿Tailscale activo?)".to_string())?
        .map_err(|e| format!("no se pudo conectar: {e}"))?;
    // Tailscale SSH: la ACL ya autorizó a este equipo; basta la autenticación «none».
    let auth = s.authenticate_none(eq.usuario.as_str()).await.map_err(|e| format!("autenticación: {e}"))?;
    if !auth.success() {
        return Err("el equipo rechazó la conexión (revisa la ACL de Tailscale SSH)".into());
    }
    let canal = s.channel_open_session().await.map_err(|e| e.to_string())?;
    canal.exec(true, PUENTE).await.map_err(|e| e.to_string())?;
    let (mut lector, mut escritor) = tokio::io::split(canal.into_stream());
    // Nada viejo de antes de conectar.
    while rx.try_recv().is_ok() {}

    escritor
        .write_all(&proto::trama_json(&Cliente::Hola { version: proto::VERSION }))
        .await
        .map_err(|e| e.to_string())?;
    if gen.load(Ordering::SeqCst) != mia {
        return Ok(());
    }
    crate::registrar(&format!("{}: conectada", eq.nombre));
    conectada.store(true, Ordering::SeqCst);
    let _ = app.emit("pc-conexion", json!({ "m": m, "estado": "conectada", "texto": eq.nombre }));

    let mut buf: Vec<u8> = Vec::with_capacity(64 * 1024);
    let mut trozo = vec![0u8; 32 * 1024];
    loop {
        if gen.load(Ordering::SeqCst) != mia {
            return Ok(());
        }
        tokio::select! {
            n = lector.read(&mut trozo) => {
                let n = n.map_err(|e| e.to_string())?;
                if n == 0 {
                    return Ok(());
                }
                buf.extend_from_slice(&trozo[..n]);
                tramas(app, m, &mut buf, visible)?;
            }
            salida = rx.recv() => {
                let Some(t) = salida else { return Ok(()) };
                escritor.write_all(&t).await.map_err(|e| e.to_string())?;
            }
            _ = tokio::time::sleep(Duration::from_secs(5)) => {}
        }
    }
}

/// Id del aviso de un agente (lejos del 1, que es el aviso fijo del servicio).
fn id_aviso(m: usize, id: u64) -> i32 {
    (1000 + (m as i64) * 100_000 + (id as i64 % 100_000)).min(i32::MAX as i64) as i32
}

/// Avisos de permiso mostrados (para quitarlos cuando el permiso se resuelve).
fn avisados() -> &'static Mutex<std::collections::HashSet<i32>> {
    static A: std::sync::OnceLock<Mutex<std::collections::HashSet<i32>>> = std::sync::OnceLock::new();
    A.get_or_init(|| Mutex::new(std::collections::HashSet::new()))
}

fn quitar_avisos_resueltos(app: &AppHandle, m: usize, msg: &Value) {
    let en_permiso: std::collections::HashSet<i32> = msg
        .get("lista")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|a| a.pointer("/estado/e").and_then(Value::as_str) == Some("permiso"))
        .filter_map(|a| a.get("id").and_then(Value::as_u64))
        .map(|id| id_aviso(m, id))
        .collect();
    let lo = id_aviso(m, 0);
    let hi = lo + 100_000;
    let quitar: Vec<i32> = {
        let mut av = avisados().lock().unwrap();
        let q: Vec<i32> = av.iter().copied().filter(|n| *n >= lo && *n < hi && !en_permiso.contains(n)).collect();
        for n in &q {
            av.remove(n);
        }
        q
    };
    if !quitar.is_empty() {
        let _ = app.notification().remove_active(quitar);
    }
}

/// Saca las tramas completas del búfer y se las pasa a la interfaz.
fn tramas(app: &AppHandle, m: usize, buf: &mut Vec<u8>, visible: &AtomicBool) -> Result<(), String> {
    let b64 = base64::engine::general_purpose::STANDARD;
    loop {
        if buf.len() < 4 {
            return Ok(());
        }
        let largo = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
        if largo == 0 || largo > proto::MAX_TRAMA {
            return Err("trama inválida del daemon".into());
        }
        if buf.len() < 4 + largo {
            return Ok(());
        }
        let t: Vec<u8> = buf.drain(..4 + largo).skip(4).collect();
        match t[0] {
            0 => {
                let Ok(msg) = serde_json::from_slice::<Value>(&t[1..]) else { continue };
                let tipo = msg.get("m").and_then(Value::as_str);
                if tipo == Some("aviso") && !visible.load(Ordering::SeqCst) {
                    let titulo = msg.get("titulo").and_then(Value::as_str).unwrap_or("PandaColmena");
                    let texto = msg.get("texto").and_then(Value::as_str).unwrap_or("");
                    let id = msg.get("id").and_then(Value::as_u64).unwrap_or(0);
                    // Un aviso por agente (el nuevo reemplaza al anterior); si pide permiso, con botones
                    // y con el detalle del permiso, para no aprobar otro distinto con un aviso viejo.
                    let nid = id_aviso(m, id);
                    let mut b = app
                        .notification()
                        .builder()
                        .id(nid)
                        .title(titulo)
                        .body(texto)
                        .extra("m", m)
                        .extra("id", id)
                        .extra("texto", texto);
                    if titulo.ends_with("pide permiso") {
                        b = b.action_type_id("permiso");
                        avisados().lock().unwrap().insert(nid);
                    }
                    let _ = b.show();
                }
                // Un permiso resuelto en otro lado: se quita su aviso.
                if tipo == Some("agentes") {
                    quitar_avisos_resueltos(app, m, &msg);
                }
                let _ = app.emit("pc-mensaje", json!({ "m": m, "msg": msg }));
            }
            1 if t.len() >= 5 => {
                let id = u32::from_be_bytes([t[1], t[2], t[3], t[4]]);
                let _ = app.emit("pc-datos", json!({ "m": m, "id": id, "d": b64.encode(&t[5..]) }));
            }
            _ => {}
        }
    }
}
