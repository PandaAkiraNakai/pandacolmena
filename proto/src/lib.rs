//! Protocolo entre `pandacolmenad` (el daemon de cada equipo) y sus clientes: la app `pandacolmena`,
//! los hooks de Claude Code y el puente por SSH.
//!
//! Transporte: un flujo de bytes (socket Unix local, o stdin/stdout de `ssh torre pandacolmenad puente`)
//! con tramas `[u32 largo BE][u8 tipo][carga]`, donde `largo` cuenta tipo + carga.
//! - tipo 0: JSON de [`Cliente`] o [`Servidor`].
//! - tipo 1: datos de terminal: `[u32 id del agente BE][bytes]`. Del cliente al daemon es lo que
//!   escribes; del daemon al cliente, lo que el agente muestra.

use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

pub const VERSION: u32 = 2;
/// Límite de una trama: protege contra basura en el flujo.
pub const MAX_TRAMA: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tipo {
    Claude,
    OpenCode,
    Terminal,
    /// hackia: IA local de ciberseguridad (Ollama de la torre). Modelo = sec, general, coder, vision o auto.
    #[serde(rename = "hackia")]
    HackIA,
}

impl Tipo {
    pub fn nombre(self) -> &'static str {
        match self {
            Tipo::Claude => "Claude Code",
            Tipo::OpenCode => "OpenCode",
            Tipo::Terminal => "Terminal",
            Tipo::HackIA => "HackIA",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "e", rename_all = "lowercase")]
pub enum Estado {
    /// Recién lanzado, todavía sin noticias del agente.
    Iniciando,
    Trabajando,
    /// Espera que apruebes algo (ver `Agente::permiso`).
    Permiso,
    /// Te hizo una pregunta.
    Pregunta,
    /// Terminó su turno: espera tu próximo mensaje.
    Listo,
    /// El proceso salió.
    Terminado { codigo: Option<i32> },
    /// Guardado: el equipo se apagó o el daemon se reinició con el agente abierto. Se reanuda
    /// solo, en su misma conversación, al abrirlo o al escribirle.
    Dormido,
    /// Un estado que esta versión no conoce (de un daemon más nuevo): no rompe la lista.
    #[serde(other)]
    Desconocido,
}

impl Estado {
    pub fn necesita_atencion(&self) -> bool {
        matches!(self, Estado::Permiso | Estado::Pregunta)
    }
    pub fn texto(&self) -> &'static str {
        match self {
            Estado::Iniciando => "Iniciando",
            Estado::Trabajando => "Trabajando",
            Estado::Permiso => "Pide permiso",
            Estado::Pregunta => "Te pregunta",
            Estado::Listo => "Listo",
            Estado::Terminado { .. } => "Terminado",
            Estado::Dormido => "Guardado",
            Estado::Desconocido => "—",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Permiso {
    /// Id del pedido en OpenCode (para responder por su API). En Claude se responde por teclado.
    pub id: Option<String>,
    /// Sesión de OpenCode que lo pidió (puede ser la de un subagente).
    pub sesion: Option<String>,
    pub accion: String,
    pub detalle: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subagente {
    pub id: String,
    pub tipo: String,
    pub descripcion: String,
    pub activo: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tarea {
    pub texto: String,
    /// pending | in_progress | completed
    pub estado: String,
}

/// Uso que informa la statusline de Claude Code (lo que haya).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Uso {
    pub contexto_pct: Option<f64>,
    pub costo_usd: Option<f64>,
    pub cinco_h_pct: Option<f64>,
    pub cinco_h_renueva: Option<u64>,
    pub siete_d_pct: Option<f64>,
    pub siete_d_renueva: Option<u64>,
}

impl Eq for Uso {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pendiente {
    pub id: i64,
    pub titulo: String,
    pub prioridad: String,
    pub vence: Option<String>,
    pub estado: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SesionReciente {
    pub id: String,
    pub titulo: String,
    /// Segundos Unix de la última modificación.
    pub fecha: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Detalles {
    pub rama: Option<String>,
    /// Líneas de `git status --porcelain` (estado y ruta).
    pub archivos: Vec<String>,
    /// Sesiones recientes de Claude Code en la carpeta del agente.
    pub sesiones: Vec<SesionReciente>,
}

/// Una conversación guardada en un equipo (historial del celular), para reanudarla.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SesionGuardada {
    /// Claude u OpenCode.
    pub herramienta: Tipo,
    pub id: String,
    pub titulo: String,
    pub carpeta: String,
    /// Segundos Unix de la última vez que se usó.
    pub fecha: u64,
}

/// Cómo iban los límites de Claude en un momento (para el gráfico de uso).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MuestraUso {
    pub t: u64,
    pub cinco_h: Option<f64>,
    pub siete_d: Option<f64>,
    #[serde(default)]
    pub cinco_h_renueva: Option<u64>,
    #[serde(default)]
    pub siete_d_renueva: Option<u64>,
}

/// Gasto en OpenCode (USD) según el costo de sus sesiones.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GastoOpenCode {
    pub disponible: bool,
    pub hoy: f64,
    pub semana: f64,
    pub mes: f64,
}

/// Un mensaje de la conversación de un agente (vista de chat del celular).
/// `rol`: usuario, asistente o herramienta.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mensaje {
    pub rol: String,
    pub texto: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mascota {
    pub num: u32,
    pub shiny: bool,
    pub nombre: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agente {
    pub id: u32,
    pub nombre: String,
    pub tipo: Tipo,
    pub carpeta: String,
    pub modelo: Option<String>,
    pub estado: Estado,
    pub permiso: Option<Permiso>,
    pub subagentes: Vec<Subagente>,
    /// Segundos Unix.
    pub creado: u64,
    pub cambio: u64,
    /// Id de sesión de Claude Code u OpenCode, si se conoce.
    pub sesion: Option<String>,
    /// Tarea con que se lanzó (la usa el enrutador).
    pub tarea: Option<String>,
    #[serde(default)]
    pub esfuerzo: Option<String>,
    /// Título de la sesión (Claude Code u OpenCode).
    #[serde(default)]
    pub titulo: Option<String>,
    #[serde(default)]
    pub turnos: u32,
    /// Cuándo empezó el turno en curso (segundos Unix).
    #[serde(default)]
    pub turno_desde: Option<u64>,
    /// Lista de tareas del agente (TodoWrite).
    #[serde(default)]
    pub tareas: Vec<Tarea>,
    #[serde(default)]
    pub uso: Option<Uso>,
    /// Pokémon de la mascota de esta sesión de Claude (lo dibuja la app).
    #[serde(default)]
    pub mascota: Option<Mascota>,
    /// Sesión de Claude Code abierta fuera de PandaColmena (sin terminal propia).
    #[serde(default)]
    pub externo: bool,
    #[serde(default)]
    pub pid: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "m", rename_all = "lowercase")]
pub enum Cliente {
    Hola { version: u32 },
    Crear {
        tipo: Tipo,
        carpeta: String,
        nombre: Option<String>,
        modelo: Option<String>,
        tarea: Option<String>,
        /// Reanudar esta sesión de Claude Code (`claude --resume`).
        #[serde(default)]
        reanudar: Option<String>,
        /// Effort de Claude Code (`claude --effort`), lo elige el enrutador.
        #[serde(default)]
        esfuerzo: Option<String>,
    },
    /// Empieza a recibir la salida del agente (primero lo que ya mostró).
    /// `movil`: pantalla secundaria (el celular). Si hay una pantalla normal mirando, nunca cambia el
    /// tamaño de la terminal: se adapta ella (le llega `Servidor::Tamano`).
    Adjuntar { id: u32, cols: u16, filas: u16, #[serde(default)] movil: bool },
    Soltar { id: u32 },
    Tamano { id: u32, cols: u16, filas: u16, #[serde(default)] movil: bool },
    Terminar { id: u32 },
    Renombrar { id: u32, nombre: String },
    /// Responder el permiso pendiente. `siempre` solo aplica a OpenCode.
    Responder { id: u32, aprobar: bool, siempre: bool },
    /// Evento de un hook de Claude Code (lo envía `pandacolmenad hook`). `agente` = 0 si la sesión
    /// no la lanzó PandaColmena; entonces `pid` es el proceso de Claude.
    Hook { agente: u32, evento: serde_json::Value, #[serde(default)] pid: Option<u32> },
    /// JSON de la statusline de Claude Code (lo envía `pandacolmenad estado`).
    Estado { agente: u32, datos: serde_json::Value, #[serde(default)] pid: Option<u32> },
    /// Escribe texto en la terminal del agente (por ejemplo `/model opus` + Enter).
    Comando { id: u32, texto: String },
    Detalles { id: u32 },
    /// Manda a la papelera una sesión reciente de Claude Code de esa carpeta.
    Papelera { carpeta: String, sesion: String },
    /// Subcarpetas de una carpeta del equipo (para elegir dónde lanzar un agente).
    Carpetas { ruta: String },
    /// Orden para el programa `mascota`: otro, aleatorio, ocultar, mostrar o un nombre de Pokémon.
    Mascota { orden: String },
    /// Cierra los agentes HackIA y descarga de la gráfica los modelos locales de Ollama.
    ApagarLocales,
    /// Recibir la conversación del agente como mensajes (chat del celular), y dejar de recibirla.
    Conversacion { id: u32 },
    SoltarConversacion { id: u32 },
    /// Conversaciones recientes del equipo (responde `Historial`).
    Historial,
    /// Un archivo para el agente (base64): se guarda en su carpeta (responde `ArchivoGuardado`).
    Archivo { id: u32, nombre: String, datos: String },
    /// Límites de Claude en el tiempo y gasto de OpenCode (responde `Uso`).
    Uso,
    /// Modelos de OpenCode disponibles en el equipo (responde `Modelos`).
    Modelos,
    /// Crea un agente eligiendo el modelo con el enrutador del equipo (para el celular).
    /// `uso`: el % más alto de los límites de Claude que ve el cliente.
    CrearAuto { carpeta: String, nombre: Option<String>, tarea: String, #[serde(default)] uso: f64 },
    Pendientes,
    PendienteHecho { id: i64 },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "m", rename_all = "lowercase")]
pub enum Servidor {
    Bienvenida { maquina: String, version: u32 },
    Agentes { lista: Vec<Agente> },
    /// Algo que conviene avisar (cambio a permiso, pregunta, listo, error).
    Aviso { id: u32, titulo: String, texto: String },
    Error { texto: String },
    Detalles { id: u32, detalles: Detalles },
    Pendientes { lista: Vec<Pendiente> },
    /// Respuesta a Carpetas: la ruta completa y sus subcarpetas visibles, ordenadas.
    Carpetas { ruta: String, hijas: Vec<String> },
    /// Modelos de IA locales cargados en el Ollama de este equipo (cambia solo cuando cambian).
    Locales { modelos: Vec<String> },
    /// Mensajes de la conversación de un agente: reemplazan los que había desde el índice `desde`.
    Conversacion { id: u32, desde: usize, mensajes: Vec<Mensaje> },
    /// Lo que muestra ahora la terminal del agente, cuando te pide algo ahí (confirmación,
    /// permiso, menú). Vacío = ya no pide nada. Va a quien recibe la conversación (el chat).
    Pantalla { id: u32, texto: String },
    Historial { sesiones: Vec<SesionGuardada> },
    ArchivoGuardado { id: u32, ruta: String },
    Uso { muestras: Vec<MuestraUso>, opencode: GastoOpenCode },
    /// La terminal de un agente cambió de tamaño (otra pantalla la tomó: la app y el celular
    /// pueden mirar el mismo agente). Quien la mira con otro tamaño se adapta sin romperse.
    Tamano { id: u32, cols: u16, filas: u16 },
    Modelos { opencode: Vec<String> },
    /// Qué eligió el enrutador para un `CrearAuto`.
    Enrutado { explicacion: String },
}

pub enum Trama {
    Json(Vec<u8>),
    Datos(u32, Vec<u8>),
}

pub fn escribir_json<W: Write, T: Serialize>(w: &mut W, msg: &T) -> io::Result<()> {
    let carga = serde_json::to_vec(msg).map_err(io::Error::other)?;
    let mut buf = Vec::with_capacity(5 + carga.len());
    buf.extend_from_slice(&((carga.len() as u32 + 1).to_be_bytes()));
    buf.push(0);
    buf.extend_from_slice(&carga);
    w.write_all(&buf)?;
    w.flush()
}

pub fn escribir_datos<W: Write>(w: &mut W, id: u32, datos: &[u8]) -> io::Result<()> {
    let mut buf = Vec::with_capacity(9 + datos.len());
    buf.extend_from_slice(&((datos.len() as u32 + 5).to_be_bytes()));
    buf.push(1);
    buf.extend_from_slice(&id.to_be_bytes());
    buf.extend_from_slice(datos);
    w.write_all(&buf)?;
    w.flush()
}

/// Codifica una trama en memoria (para colas que escriben después).
pub fn trama_json<T: Serialize>(msg: &T) -> Vec<u8> {
    let mut v = Vec::new();
    let _ = escribir_json(&mut v, msg);
    v
}

pub fn trama_datos(id: u32, datos: &[u8]) -> Vec<u8> {
    let mut v = Vec::new();
    let _ = escribir_datos(&mut v, id, datos);
    v
}

/// Lee una trama completa. `Ok(None)` = fin del flujo.
pub fn leer<R: Read>(r: &mut R) -> io::Result<Option<Trama>> {
    let mut cab = [0u8; 4];
    match r.read_exact(&mut cab) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let largo = u32::from_be_bytes(cab) as usize;
    if largo == 0 || largo > MAX_TRAMA {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "trama inválida"));
    }
    let mut buf = vec![0u8; largo];
    r.read_exact(&mut buf)?;
    match buf[0] {
        0 => Ok(Some(Trama::Json(buf.split_off(1)))),
        1 if largo >= 5 => {
            let id = u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]);
            Ok(Some(Trama::Datos(id, buf.split_off(5))))
        }
        _ => Err(io::Error::new(io::ErrorKind::InvalidData, "tipo de trama desconocido")),
    }
}

/// Ruta del socket del daemon: `$XDG_RUNTIME_DIR/pandacolmena.sock`.
pub fn ruta_socket() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(format!("/run/user/{}", unsafe_uid())));
    base.join("pandacolmena.sock")
}

fn unsafe_uid() -> u32 {
    // Sin dependencia de libc: el uid sale del dueño de /proc/self.
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self").map(|m| m.uid()).unwrap_or(1000)
}

pub fn ahora() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn ida_y_vuelta() {
        let mut buf = Vec::new();
        escribir_json(&mut buf, &Cliente::Hola { version: VERSION }).unwrap();
        escribir_datos(&mut buf, 7, b"hola").unwrap();
        let mut r = &buf[..];
        match leer(&mut r).unwrap().unwrap() {
            Trama::Json(j) => assert!(matches!(
                serde_json::from_slice::<Cliente>(&j).unwrap(),
                Cliente::Hola { version: VERSION }
            )),
            _ => panic!(),
        }
        match leer(&mut r).unwrap().unwrap() {
            Trama::Datos(id, d) => assert_eq!((id, d.as_slice()), (7, &b"hola"[..])),
            _ => panic!(),
        }
        assert!(leer(&mut r).unwrap().is_none());
    }
}
