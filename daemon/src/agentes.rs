//! Estado del daemon: agentes vivos, conexiones y la traducción de hooks a estados.

use crate::{Compartido, opencode};
use pandacolmena_proto::{
    self as proto, Agente, Cliente, Detalles, Estado, Pendiente, Permiso, SesionReciente, Servidor, Subagente,
    Mascota, Tarea, Tipo, Uso,
};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::Arc;

/// Una conexión con un cliente: su cola de salida (acotada) y la marca para cortarla si se llena
/// (un cliente que dejó de leer no debe hacer crecer la memoria del daemon sin fin).
pub struct Conexion {
    pub tx: SyncSender<Vec<u8>>,
    pub cortar: Arc<AtomicBool>,
}

impl Conexion {
    fn mandar(&self, t: Vec<u8>) {
        if let Err(TrySendError::Full(_)) = self.tx.try_send(t) {
            self.cortar.store(true, Ordering::SeqCst);
        }
    }
}

/// Tamaño de terminal razonable (uno absurdo haría reservar gigas de memoria).
fn acotar(cols: u16, filas: u16) -> (u16, u16) {
    (cols.clamp(2, 1000), filas.clamp(2, 500))
}

/// Señal al grupo de procesos del agente, sin bloquear al daemon: primero SIGHUP y, si a los
/// 3 segundos sigue vivo, SIGKILL.
fn matar(pid: u32) {
    thread::spawn(move || {
        let grupo = format!("-{pid}");
        let _ = std::process::Command::new("kill").args(["-HUP", "--", &grupo]).status();
        thread::sleep(std::time::Duration::from_secs(3));
        if std::path::Path::new(&format!("/proc/{pid}")).exists() {
            let _ = std::process::Command::new("kill").args(["-KILL", "--", &grupo]).status();
        }
    });
}
use std::thread;

/// Cuánto de lo que mostró cada agente se guarda para redibujarlo al conectarse.
const HISTORIAL: usize = 2 * 1024 * 1024;

pub struct Vivo {
    pub info: Agente,
    /// Sin terminal en las sesiones de Claude abiertas fuera de PandaColmena.
    escritor: Option<Escritor>,
    master: Option<Box<dyn MasterPty + Send>>,
    hijo: Option<Box<dyn Child + Send + Sync>>,
    historial: VecDeque<u8>,
    suscriptores: HashSet<u64>,
    /// Descripciones de llamadas a la herramienta Agent que aún no avisan SubagentStart.
    tareas_pendientes: VecDeque<(String, String)>,
    tamano: (u16, u16),
    /// Tamaño de cada pantalla que mira este agente (conexión → columnas, filas). La terminal
    /// toma el de quien la usó por última vez (como tmux): escribir o volver a ella la recupera.
    vistas: HashMap<u64, Vista>,
    /// Se pidió detenerlo: al terminar, sale de la lista.
    quitar_al_salir: bool,
    /// Ya se procesó la salida de su proceso.
    finalizado: bool,
    /// Cuándo lo lanzó este daemon (segundos Unix); None = restaurado o externo.
    pub lanzado: Option<u64>,
    /// Copia en texto de la pantalla de su terminal (para mostrarla en el chat del celular).
    pantalla: Option<vt100::Parser>,
    /// Se está reanudando (estaba guardado): lo que se escriba espera en `pendiente`.
    despertando: bool,
    pendiente: Vec<u8>,
    /// Conversación de Claude ya leída: (ruta, bytes leídos, último nombre de /rename visto).
    leido: Option<(String, u64, Option<String>)>,
}

/// Una pantalla que mira la terminal de un agente.
#[derive(Clone, Copy)]
struct Vista {
    tam: (u16, u16),
    /// El celular: se adapta al tamaño de las pantallas normales, nunca se lo impone.
    movil: bool,
}

pub struct Daemon {
    pub maquina: String,
    pub agentes: BTreeMap<u32, Vivo>,
    conexiones: HashMap<u64, Conexion>,
    siguiente: u32,
    /// Sesiones externas de Claude: session_id → id del agente.
    externos: HashMap<String, u32>,
    /// Modelos de IA locales cargados en Ollama (ver `locales`).
    pub locales: Vec<String>,
    /// (conexión, agente) que reciben la conversación como mensajes (el chat del celular).
    /// Valor: número de la suscripción vigente (una nueva reemplaza a la anterior).
    pub conversaciones: HashMap<(u64, u32), u64>,
    /// Lo último escrito en el archivo de agentes guardados (se reescribe solo si cambia).
    guardado: std::cell::RefCell<Vec<crate::persistencia::Guardado>>,
}

impl Daemon {
    pub fn new(maquina: String) -> Self {
        Self { maquina, agentes: BTreeMap::new(), conexiones: HashMap::new(), siguiente: 1, externos: HashMap::new(), locales: Vec::new(), conversaciones: HashMap::new(), guardado: Default::default() }
    }

    pub fn conectar(&mut self, id: u64, c: Conexion) {
        c.mandar(proto::trama_json(&Servidor::Bienvenida { maquina: self.maquina.clone(), version: proto::VERSION }));
        c.mandar(proto::trama_json(&self.lista()));
        c.mandar(crate::locales::trama(&self.locales));
        self.conexiones.insert(id, c);
    }

    pub fn conectada(&self, conexion: u64) -> bool {
        self.conexiones.contains_key(&conexion)
    }

    pub fn desconectar(&mut self, id: u64) {
        self.conexiones.remove(&id);
        self.conversaciones.retain(|(c, _), _| *c != id);
        let mirados: Vec<u32> = self
            .agentes
            .values()
            .filter(|a| a.suscriptores.contains(&id) || a.vistas.contains_key(&id))
            .map(|a| a.info.id)
            .collect();
        for ag in mirados {
            self.soltar_vista(id, ag);
        }
        for a in self.agentes.values_mut() {
            a.suscriptores.remove(&id);
        }
    }

    pub fn enviar(&self, conexion: u64, trama: Vec<u8>) {
        if let Some(c) = self.conexiones.get(&conexion) {
            c.mandar(trama);
        }
    }

    fn lista(&self) -> Servidor {
        Servidor::Agentes { lista: self.agentes.values().map(|a| a.info.clone()).collect() }
    }

    /// Manda la lista a todas las conexiones (después de cualquier cambio de estado).
    pub fn difundir(&self) {
        let t = proto::trama_json(&self.lista());
        for c in self.conexiones.values() {
            c.mandar(t.clone());
        }
        // Cada cambio de la lista queda guardado (por si se apaga el equipo).
        let lista: Vec<_> = self.agentes.values().filter_map(|a| crate::persistencia::de(&a.info)).collect();
        if *self.guardado.borrow() != lista {
            crate::persistencia::escribir(&lista);
            *self.guardado.borrow_mut() = lista;
        }
    }

    pub fn difundir_locales(&self) {
        let t = crate::locales::trama(&self.locales);
        for c in self.conexiones.values() {
            c.mandar(t.clone());
        }
    }

    /// Detiene un agente propio; al terminar sale de la lista (si ya terminó, sale al tiro).
    pub fn detener(&mut self, id: u32) {
        let Some(a) = self.agentes.get_mut(&id) else { return };
        // Terminado o guardado (sin proceso): sale de la lista al tiro.
        if matches!(a.info.estado, Estado::Terminado { .. }) || a.hijo.is_none() {
            self.agentes.remove(&id);
        } else {
            a.quitar_al_salir = true;
            if let Some(pid) = a.hijo.as_ref().and_then(|h| h.process_id()) {
                matar(pid);
            }
        }
    }

    pub fn avisar(&self, id: u32, titulo: String, texto: String) {
        let t = proto::trama_json(&Servidor::Aviso { id, titulo, texto });
        for c in self.conexiones.values() {
            c.mandar(t.clone());
        }
    }

    /// Lo que escribe una pantalla: si la terminal tiene el tamaño de otra, primero toma el suyo.
    pub fn escribir_desde(&mut self, conexion: u64, id: u32, bytes: &[u8]) {
        self.tomar_tamano(conexion, id);
        self.escribir(id, bytes);
    }

    /// La terminal pasa al tamaño de esta pantalla y se avisa a las demás que la miran.
    /// Una pantalla de celular solo manda si no hay ninguna normal mirando.
    pub fn tomar_tamano(&mut self, conexion: u64, id: u32) {
        let Some(a) = self.agentes.get_mut(&id) else { return };
        let Some(&v) = a.vistas.get(&conexion) else { return };
        if v.movil && a.vistas.values().any(|o| !o.movil) {
            return;
        }
        let t = v.tam;
        if t == a.tamano || t.0 == 0 || t.1 == 0 {
            return;
        }
        self.redimensionar(id, t);
    }

    fn redimensionar(&mut self, id: u32, t: (u16, u16)) {
        let Some(a) = self.agentes.get_mut(&id) else { return };
        if let Some(m) = a.master.as_ref() {
            let _ = m.resize(tam(t.0, t.1));
        }
        if let Some(p) = a.pantalla.as_mut() {
            if let (Some(f), Some(c)) = (std::num::NonZeroU16::new(t.1), std::num::NonZeroU16::new(t.0)) {
                p.screen_mut().set_size(f, c);
            }
        }
        a.tamano = t;
        let trama = proto::trama_json(&Servidor::Tamano { id, cols: t.0, filas: t.1 });
        let subs: Vec<u64> = a.suscriptores.iter().copied().collect();
        for s in subs {
            self.enviar(s, trama.clone());
        }
    }

    /// Una pantalla dejó de mirar: si la terminal tenía su tamaño, vuelve al de otra que siga mirando.
    fn soltar_vista(&mut self, conexion: u64, id: u32) {
        let Some(a) = self.agentes.get_mut(&id) else { return };
        a.suscriptores.remove(&conexion);
        let Some(v) = a.vistas.remove(&conexion) else { return };
        if v.tam != a.tamano {
            return;
        }
        // Vuelve al tamaño de otra pantalla: primero las normales, después el celular.
        let otra = a.vistas.values().max_by_key(|o| (!o.movil, (o.tam.0 as u32) * (o.tam.1 as u32))).map(|o| o.tam);
        if let Some(t) = otra {
            self.redimensionar(id, t);
        }
    }

    pub fn escribir(&mut self, id: u32, bytes: &[u8]) {
        if let Some(w) = self.agentes.get_mut(&id).and_then(|a| a.escritor.as_mut()) {
            let _ = w.write_all(bytes);
            let _ = w.flush();
        }
    }

    /// Cambia el estado y avisa si pasa a algo que te necesita.
    pub fn cambiar_estado(&mut self, id: u32, nuevo: Estado) {
        let Some(a) = self.agentes.get_mut(&id) else { return };
        if a.info.estado == nuevo {
            return;
        }
        let antes = std::mem::replace(&mut a.info.estado, nuevo.clone());
        a.info.cambio = proto::ahora();
        let duracion = a.info.turno_desde.map(|t| a.info.cambio.saturating_sub(t)).unwrap_or(0);
        if matches!(nuevo, Estado::Listo | Estado::Terminado { .. }) {
            a.info.turno_desde = None;
        }
        if !matches!(nuevo, Estado::Permiso) {
            a.info.permiso = None;
        }
        let nombre = a.info.nombre.clone();
        let detalle = a.info.permiso.as_ref().map(|p| format!("{} {}", p.accion, p.detalle));
        let aviso = match &nuevo {
            Estado::Permiso => Some(("pide permiso".to_string(), detalle.unwrap_or_default())),
            Estado::Pregunta => Some(("te hace una pregunta".into(), String::new())),
            Estado::Listo if antes == Estado::Trabajando && duracion >= 10 => {
                Some(("terminó".into(), format!("tardó {}", tiempo(duracion))))
            }
            Estado::Terminado { codigo } => {
                Some(("se cerró".into(), codigo.map(|c| format!("código {c}")).unwrap_or_default()))
            }
            _ => None,
        };
        if let Some((que, texto)) = aviso {
            self.avisar(id, format!("{nombre} {que}"), texto.trim().to_string());
        }
    }

    /// Agente de una sesión de Claude abierta fuera de PandaColmena (lo crea la primera vez).
    fn externo(&mut self, sesion: &str, pid: u32, cwd: &str) -> Option<u32> {
        if let Some(&id) = self.externos.get(sesion) {
            if self.agentes.contains_key(&id) {
                return Some(id);
            }
        }
        // Un aviso tardío de una sesión que ya se cerró no la vuelve a agregar.
        if !std::path::Path::new(&format!("/proc/{pid}")).exists() {
            return None;
        }
        let id = self.siguiente;
        self.siguiente += 1;
        let base = std::path::Path::new(cwd)
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "inicio".into());
        let ahora = proto::ahora();
        let info = Agente {
            id,
            nombre: format!("Claude · {base}"),
            tipo: Tipo::Claude,
            carpeta: cwd.to_string(),
            modelo: None,
            estado: Estado::Listo,
            permiso: None,
            subagentes: Vec::new(),
            creado: ahora,
            cambio: ahora,
            sesion: Some(sesion.to_string()),
            tarea: None,
            esfuerzo: None,
            titulo: None,
            turnos: 0,
            turno_desde: None,
            tareas: Vec::new(),
            uso: None,
            externo: true,
            pid: Some(pid),
            mascota: None,
        };
        self.agentes.insert(
            id,
            Vivo {
                info,
                escritor: None,
                pantalla: None,
                master: None,
                hijo: None,
                historial: VecDeque::new(),
                suscriptores: HashSet::new(),
                tareas_pendientes: VecDeque::new(),
                tamano: (0, 0),
                vistas: HashMap::new(),
                quitar_al_salir: false,
                finalizado: false,
                lanzado: None,
                despertando: false,
                pendiente: Vec::new(),
                leido: None,
            },
        );
        self.externos.insert(sesion.to_string(), id);
        Some(id)
    }

    /// Quita las sesiones externas cuyo proceso de Claude ya no existe.
    pub fn limpiar_externos(&mut self) -> bool {
        let muertos: Vec<u32> = self
            .agentes
            .values()
            .filter(|a| a.info.externo)
            .filter(|a| a.info.pid.is_none_or(|p| !std::path::Path::new(&format!("/proc/{p}")).exists()))
            .map(|a| a.info.id)
            .collect();
        for id in &muertos {
            self.agentes.remove(id);
        }
        self.externos.retain(|_, id| !muertos.contains(id));
        !muertos.is_empty()
    }

    /// Busca el agente de OpenCode dueño de una sesión (o de su sesión raíz).
    pub fn agente_de_sesion(&self, sesion: &str) -> Option<u32> {
        self.agentes
            .values()
            .find(|a| a.info.tipo == Tipo::OpenCode && a.info.sesion.as_deref() == Some(sesion))
            .map(|a| a.info.id)
    }

    pub fn info_mut(&mut self, id: u32) -> Option<&mut Agente> {
        self.agentes.get_mut(&id).map(|a| &mut a.info)
    }
}

pub fn manejar(daemon: &Compartido, conexion: u64, msg: Cliente) {
    match msg {
        Cliente::Hola { .. } => {}
        Cliente::Crear { tipo, carpeta, nombre, modelo, tarea, reanudar, esfuerzo } => {
            if let Err(e) = crear(daemon, tipo, carpeta, nombre, modelo, tarea, reanudar, esfuerzo) {
                daemon.lock().unwrap().enviar(
                    conexion,
                    proto::trama_json(&Servidor::Error { texto: format!("no se pudo lanzar: {e}") }),
                );
            }
        }
        Cliente::Adjuntar { id, cols, filas, movil } => {
            let (cols, filas) = acotar(cols, filas);
            // Guardado: se reanuda antes de mostrarlo.
            let dormido = daemon.lock().unwrap().agentes.get(&id).is_some_and(|a| a.info.estado == Estado::Dormido);
            if dormido {
                if let Err(e) = despertar(daemon, id) {
                    daemon.lock().unwrap().enviar(
                        conexion,
                        proto::trama_json(&Servidor::Error { texto: format!("no se pudo reanudar: {e}") }),
                    );
                    return;
                }
            }
            // Si otro lo está despertando, se espera a que tenga terminal (hasta 5 s).
            for _ in 0..25 {
                let listo = daemon.lock().unwrap().agentes.get(&id).is_none_or(|a| a.master.is_some() || !a.despertando);
                if listo {
                    break;
                }
                thread::sleep(std::time::Duration::from_millis(200));
            }
            let mut d = daemon.lock().unwrap();
            let Some(a) = d.agentes.get_mut(&id) else { return };
            if a.master.is_none() {
                return;
            }
            a.suscriptores.insert(conexion);
            // El historial tiene tope: lo que el agente activó al arrancar (pantalla alternativa,
            // mouse para desplazarse con el touchpad, pegado entre corchetes…) puede haberse caído.
            // Se pone primero el estado vigente (lo sabe la copia de su pantalla), así el historial
            // se dibuja ya en la pantalla correcta y con el mouse activo.
            let mut todo: Vec<u8> = Vec::with_capacity(a.historial.len() + 64);
            if let Some(p) = a.pantalla.as_ref() {
                let s = p.screen();
                if s.alternate_screen() {
                    todo.extend_from_slice(b"\x1b[?1049h");
                }
                todo.extend_from_slice(s.input_mode_formatted().as_bytes());
            }
            let (ant, pos) = a.historial.as_slices();
            todo.extend_from_slice(ant);
            todo.extend_from_slice(pos);
            a.vistas.insert(conexion, Vista { tam: (cols, filas), movil });
            let manda = !movil || !a.vistas.values().any(|o| !o.movil);
            // Tamaño con que se dibujará: el de esta pantalla si manda, si no el que ya tiene.
            let t = if manda || a.tamano.0 == 0 { (cols, filas) } else { a.tamano };
            // Primero el tamaño (así el celular se adapta antes de recibir el historial) y luego
            // se fuerza a la interfaz del agente a redibujarse entera.
            d.enviar(conexion, proto::trama_json(&Servidor::Tamano { id, cols: t.0, filas: t.1 }));
            d.enviar(conexion, proto::trama_datos(id, &todo));
            if let Some(a) = d.agentes.get_mut(&id) {
                if let Some(m) = a.master.as_ref() {
                    let _ = m.resize(tam(t.0, t.1.saturating_sub(1).max(1)));
                }
                a.tamano = (0, 0);
            }
            drop(d);
            // El tamaño real un instante después: si los dos cambios llegan juntos, algunos agentes
            // (OpenCode) los toman como uno solo, no ven cambio y no se redibujan.
            let d = daemon.clone();
            thread::spawn(move || {
                thread::sleep(std::time::Duration::from_millis(150));
                d.lock().unwrap().redimensionar(id, t);
            });
        }
        Cliente::Soltar { id } => daemon.lock().unwrap().soltar_vista(conexion, id),
        Cliente::Tamano { id, cols, filas, movil } => {
            if cols == 0 || filas == 0 {
                return;
            }
            let (cols, filas) = acotar(cols, filas);
            let mut d = daemon.lock().unwrap();
            // Solo cuenta quien mira la terminal (una vista suelta trabaría el tamaño para siempre).
            if let Some(a) = d.agentes.get_mut(&id).filter(|a| a.suscriptores.contains(&conexion)) {
                a.vistas.insert(conexion, Vista { tam: (cols, filas), movil });
            }
            d.tomar_tamano(conexion, id);
        }
        Cliente::Terminar { id } => {
            let mut d = daemon.lock().unwrap();
            let Some(a) = d.agentes.get_mut(&id) else { return };
            if a.info.externo {
                // Sesión de Claude abierta fuera: se cierra su proceso (la conversación queda guardada).
                if let Some(pid) = a.info.pid {
                    let _ = std::process::Command::new("kill").args(["-TERM", &pid.to_string()]).status();
                }
                d.agentes.remove(&id);
                d.externos.retain(|_, x| *x != id);
            } else {
                d.detener(id);
            }
            d.difundir();
        }
        Cliente::Renombrar { id, nombre } => {
            let nombre = nombre.split_whitespace().collect::<Vec<_>>().join(" ");
            if nombre.is_empty() {
                return;
            }
            let mut d = daemon.lock().unwrap();
            let Some(a) = d.agentes.get_mut(&id) else { return };
            a.info.nombre = nombre.clone();
            if a.info.tipo == Tipo::Claude {
                a.info.titulo = Some(nombre.clone());
                if let Some(sesion) = a.info.sesion.clone() {
                    let listo = matches!(a.info.estado, Estado::Listo);
                    if let (Some(w), true) = (a.escritor.as_mut(), listo) {
                        // Claude en una terminal nuestra y esperando: se renombra con su propio /rename,
                        // así el nombre queda guardado y Claude Code no lo pisa.
                        let _ = w.write_all(format!("/rename {nombre}").as_bytes());
                        let _ = w.flush();
                        let _ = w.write_all(b"\r");
                        let _ = w.flush();
                    } else if matches!(a.info.estado, Estado::Terminado { .. }) {
                        // Ya no corre: se escribe el nombre en la conversación guardada.
                        let ruta = format!("{}/{}.jsonl", carpeta_proyecto(&a.info.carpeta), sesion);
                        let linea = serde_json::json!({"type": "custom-title", "customTitle": nombre, "sessionId": sesion});
                        if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(&ruta) {
                            let _ = writeln!(f, "{linea}");
                        }
                    }
                    // En los demás casos el nombre queda en PandaColmena: Claude Code vuelve a escribir
                    // su nombre antiguo en la conversación, pero solo un /rename nuevo lo cambia aquí.
                }
            }
            d.difundir();
        }
        Cliente::Responder { id, aprobar, siempre } => responder(daemon, id, aprobar, siempre),
        Cliente::Hook { agente, evento, pid } => {
            let mut d = daemon.lock().unwrap();
            let Some(id) = resolver(&mut d, agente, &evento, pid) else { return };
            if d.agentes.get(&id).is_some_and(|a| a.info.externo) && texto(&evento, "hook_event_name") == "SessionEnd" {
                d.agentes.remove(&id);
                d.externos.retain(|_, x| *x != id);
            } else {
                hook_claude(&mut d, id, &evento);
                revisar_nombre(&mut d, id, evento.get("transcript_path").and_then(Value::as_str));
            }
            d.difundir();
        }
        Cliente::Estado { agente, datos, pid } => {
            let mascota = datos.get("session_id").and_then(Value::as_str).and_then(mascota_de);
            let mut d = daemon.lock().unwrap();
            let Some(id) = resolver(&mut d, agente, &datos, pid) else { return };
            let mut cambio = aplicar_statusline(&mut d, id, &datos);
            if let Some(a) = d.info_mut(id) {
                let m = mascota.flatten();
                if a.mascota != m {
                    a.mascota = m;
                    cambio = true;
                }
            }
            if revisar_nombre(&mut d, id, datos.get("transcript_path").and_then(Value::as_str)) || cambio {
                d.difundir();
            }
        }
        Cliente::Comando { id, texto } => {
            // Por la misma vía que el teclado: si el agente está guardado, lo despierta y espera.
            datos(daemon, conexion, id, texto.as_bytes());
            datos(daemon, conexion, id, b"\r");
        }
        Cliente::Detalles { id } => {
            let carpeta = daemon.lock().unwrap().agentes.get(&id).map(|a| a.info.carpeta.clone());
            let Some(carpeta) = carpeta else { return };
            let d = daemon.clone();
            thread::spawn(move || {
                let detalles = detalles(&carpeta);
                d.lock().unwrap().enviar(conexion, proto::trama_json(&Servidor::Detalles { id, detalles }));
            });
        }
        Cliente::ApagarLocales => crate::locales::apagar(daemon),
        Cliente::Historial => {
            let d = daemon.clone();
            thread::spawn(move || {
                let t = proto::trama_json(&Servidor::Historial { sesiones: crate::extras::historial() });
                d.lock().unwrap().enviar(conexion, t);
            });
        }
        Cliente::Uso => {
            let d = daemon.clone();
            thread::spawn(move || {
                let t = proto::trama_json(&Servidor::Uso {
                    muestras: crate::extras::muestras_uso(),
                    opencode: crate::extras::gasto_opencode(),
                });
                d.lock().unwrap().enviar(conexion, t);
            });
        }
        Cliente::Archivo { id, nombre, datos } => {
            let carpeta = daemon.lock().unwrap().agentes.get(&id).map(|a| a.info.carpeta.clone());
            let r = match carpeta {
                Some(c) => crate::extras::guardar_adjunto(&c, &nombre, &datos),
                None => Err("el agente ya no existe".into()),
            };
            let msg = match r {
                Ok(ruta) => Servidor::ArchivoGuardado { id, ruta },
                Err(e) => Servidor::Error { texto: format!("no se pudo guardar el archivo: {e}") },
            };
            daemon.lock().unwrap().enviar(conexion, proto::trama_json(&msg));
        }
        Cliente::Conversacion { id } => crate::conversacion::suscribir(daemon, conexion, id),
        Cliente::SoltarConversacion { id } => crate::conversacion::soltar(daemon, conexion, id),
        Cliente::Modelos => {
            let d = daemon.clone();
            thread::spawn(move || {
                let lista = std::process::Command::new(crate::enrutador::opencode())
                    .arg("models")
                    .output()
                    .map(|o| {
                        String::from_utf8_lossy(&o.stdout)
                            .lines()
                            .map(str::trim)
                            .filter(|l| l.starts_with("opencode-go/"))
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                d.lock().unwrap().enviar(conexion, proto::trama_json(&Servidor::Modelos { opencode: lista }));
            });
        }
        Cliente::CrearAuto { carpeta, nombre, tarea, uso } => {
            let d = daemon.clone();
            thread::spawn(move || {
                use crate::enrutador;
                let cfg = enrutador::configuracion();
                let (dec, explicacion) = match enrutador::clasificar(&cfg, &tarea) {
                    Ok((cat, motivo)) => {
                        let dec = enrutador::decidir(&cfg, &cat, &motivo, uso);
                        let e = dec.explicacion.clone();
                        (dec, e)
                    }
                    Err(err) => (
                        enrutador::Decision { tipo: Tipo::Claude, modelo: None, esfuerzo: None, explicacion: String::new() },
                        format!("{err}; se usa Claude por defecto"),
                    ),
                };
                let r = crear(&d, dec.tipo, carpeta, nombre, dec.modelo, Some(tarea), None, dec.esfuerzo);
                let msg = match r {
                    Ok(()) => Servidor::Enrutado { explicacion },
                    Err(e) => Servidor::Error { texto: format!("no se pudo lanzar: {e}") },
                };
                d.lock().unwrap().enviar(conexion, proto::trama_json(&msg));
            });
        }
        Cliente::Mascota { orden } => {
            let orden = orden.trim().to_lowercase();
            if orden.is_empty() || !orden.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                return;
            }
            let home = std::env::var("HOME").unwrap_or_default();
            let salida = std::process::Command::new(format!("{home}/.local/bin/mascota")).arg(&orden).output();
            match salida {
                Ok(o) if o.status.success() => refrescar_mascotas(daemon),
                Ok(o) => {
                    let texto = String::from_utf8_lossy(&o.stdout).trim().to_string();
                    daemon.lock().unwrap().enviar(conexion, proto::trama_json(&Servidor::Error { texto }));
                }
                Err(e) => daemon.lock().unwrap().enviar(
                    conexion,
                    proto::trama_json(&Servidor::Error { texto: format!("no se pudo correr mascota: {e}") }),
                ),
            }
        }
        Cliente::Carpetas { ruta } => {
            let home = std::env::var("HOME").unwrap_or_default();
            let ruta = match ruta.trim() {
                "" | "~" => home.clone(),
                r if r.starts_with("~/") => format!("{home}{}", &r[1..]),
                r => r.to_string(),
            };
            let ruta = std::fs::canonicalize(&ruta).map(|p| p.to_string_lossy().to_string()).unwrap_or(home);
            let mut hijas: Vec<String> = std::fs::read_dir(&ruta)
                .map(|it| {
                    it.filter_map(Result::ok)
                        .filter(|e| e.path().is_dir())
                        .map(|e| e.file_name().to_string_lossy().to_string())
                        .filter(|n| !n.starts_with('.'))
                        .collect()
                })
                .unwrap_or_default();
            hijas.sort_by_key(|n| n.to_lowercase());
            daemon.lock().unwrap().enviar(conexion, proto::trama_json(&Servidor::Carpetas { ruta, hijas }));
        }
        Cliente::Papelera { carpeta, sesion } => {
            if sesion.contains('/') || sesion.is_empty() {
                return;
            }
            let base = carpeta_proyecto(&carpeta);
            let archivo = std::path::PathBuf::from(format!("{base}/{sesion}.jsonl"));
            // La conversación y, si existe, la carpeta con sus subagentes.
            let mut r = a_la_papelera(&archivo);
            let sub = std::path::PathBuf::from(format!("{base}/{sesion}"));
            if r.is_ok() && sub.is_dir() {
                r = a_la_papelera(&sub);
            }
            if let Err(e) = r {
                daemon.lock().unwrap().enviar(
                    conexion,
                    proto::trama_json(&Servidor::Error { texto: format!("no se pudo mandar a la papelera: {e}") }),
                );
            }
        }
        Cliente::Pendientes => {
            let lista = pendientes();
            daemon.lock().unwrap().enviar(conexion, proto::trama_json(&Servidor::Pendientes { lista }));
        }
        Cliente::PendienteHecho { id } => {
            let mem = format!("{}/.local/bin/mem", std::env::var("HOME").unwrap_or_default());
            let _ = std::process::Command::new(mem).args(["do", &id.to_string()]).output();
            let lista = pendientes();
            let d = daemon.lock().unwrap();
            let t = proto::trama_json(&Servidor::Pendientes { lista });
            for c in d.conexiones.keys() {
                d.enviar(*c, t.clone());
            }
        }
    }
}

fn tam(cols: u16, filas: u16) -> PtySize {
    PtySize { rows: filas.max(1), cols: cols.max(1), pixel_width: 0, pixel_height: 0 }
}

/// Comillas simples para pasar argumentos por `sh -c` / `fish -c`.
/// Escribe en la terminal de un agente desde un hilo propio: el daemon nunca queda esperando a que
/// el agente lea (si no, con el candado tomado, se colgaría todo).
#[derive(Clone)]
pub struct Escritor(std::sync::mpsc::Sender<Vec<u8>>);

impl Escritor {
    fn nuevo(mut w: Box<dyn Write + Send>) -> Self {
        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        thread::spawn(move || {
            for b in rx {
                if w.write_all(&b).is_err() {
                    break;
                }
                let _ = w.flush();
            }
        });
        Escritor(tx)
    }
    fn write_all(&mut self, b: &[u8]) -> std::io::Result<()> {
        self.0.send(b.to_vec()).map_err(|_| std::io::Error::other("terminal cerrada"))
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn expandir(carpeta: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
    if carpeta.is_empty() || carpeta == "~" {
        home
    } else if let Some(resto) = carpeta.strip_prefix("~/") {
        format!("{home}/{resto}")
    } else {
        carpeta.to_string()
    }
}

#[allow(clippy::too_many_arguments)]
fn crear(
    daemon: &Compartido,
    tipo: Tipo,
    carpeta: String,
    nombre: Option<String>,
    modelo: Option<String>,
    tarea: Option<String>,
    reanudar: Option<String>,
    esfuerzo: Option<String>,
) -> std::io::Result<()> {
    crear_en(daemon, None, tipo, carpeta, nombre, modelo, tarea, reanudar, esfuerzo)
}

/// Lanza un agente. Con `reusar` ocupa el lugar (y el id) de un agente guardado que se reanuda.
#[allow(clippy::too_many_arguments)]
fn crear_en(
    daemon: &Compartido,
    reusar: Option<u32>,
    tipo: Tipo,
    carpeta: String,
    nombre: Option<String>,
    modelo: Option<String>,
    tarea: Option<String>,
    reanudar: Option<String>,
    esfuerzo: Option<String>,
) -> std::io::Result<()> {
    let carpeta = expandir(&carpeta);
    if !std::path::Path::new(&carpeta).is_dir() {
        return Err(std::io::Error::other(format!("la carpeta {carpeta} no existe")));
    }
    let id = match reusar {
        Some(id) => id,
        None => {
            let mut d = daemon.lock().unwrap();
            let id = d.siguiente;
            d.siguiente += 1;
            id
        }
    };
    // OpenCode: la sesión la elige PandaColmena, así sabe exactamente cuál es la de este agente
    // (al reanudar se usa la que ya tenía).
    let sesion = (tipo == Tipo::OpenCode).then(|| {
        reanudar.clone().unwrap_or_else(|| format!("ses_pandacolmena{}{:04x}", proto::ahora(), id))
    });
    let reanudar = if tipo == Tipo::OpenCode { None } else { reanudar };
    // Los textos que vienen de afuera (tarea, modelo, sesión) NUNCA van dentro del comando: viajan
    // en variables de entorno y el comando solo las nombra ("$PC_TAREA"). Así no se interpretan,
    // sea cual sea la shell (fish trata distinto las comillas que bash).
    let tarea = tarea.filter(|t| !t.trim().is_empty());
    let mut variables: Vec<(&str, String)> = Vec::new();
    let programa = match tipo {
        Tipo::Claude => {
            let mut p = "claude".to_string();
            if let Some(r) = &reanudar {
                variables.push(("PC_REANUDAR", r.clone()));
                p += " --resume \"$PC_REANUDAR\"";
            }
            if let Some(m) = &modelo {
                variables.push(("PC_MODELO", m.clone()));
                p += " --model \"$PC_MODELO\"";
            }
            if let Some(e) = esfuerzo.as_deref().filter(|e| ["low", "medium", "high", "xhigh", "max"].contains(e)) {
                p += &format!(" --effort {e}");
            }
            if let Some(t) = &tarea {
                // «--»: una tarea que empieza con «-» no se toma como opción de claude.
                variables.push(("PC_TAREA", t.clone()));
                p += " -- \"$PC_TAREA\"";
            }
            Some(p)
        }
        Tipo::OpenCode => {
            variables.push(("PC_SESION", sesion.clone().unwrap_or_default()));
            let mut p = "opencode --session \"$PC_SESION\"".to_string();
            if let Some(t) = &tarea {
                variables.push(("PC_TAREA", t.clone()));
                p += " --prompt=\"$PC_TAREA\"";
            }
            Some(p)
        }
        Tipo::Terminal => None,
        Tipo::HackIA => {
            let m = modelo.as_deref().filter(|m| ["sec", "general", "coder", "vision", "auto"].contains(m)).unwrap_or("sec");
            Some(format!("\"$HOME/.local/bin/hackia\" --{m}"))
        }
    };

    // OpenCode con modelo: se crea la sesión antes, así la tarea inicial ya usa ese modelo.
    let mut modelo_pendiente = None;
    if let (Some(s), Some(m), None) = (&sesion, &modelo, reusar) {
        if let Err(e) = opencode::crear_sesion(s, &carpeta, m) {
            eprintln!("pandacolmenad: no se pudo crear la sesión {s} con {m}: {e}");
            modelo_pendiente = Some((s.clone(), m.clone()));
        }
    }

    let tarea_hackia = tarea.clone().filter(|t| tipo == Tipo::HackIA && !t.trim().is_empty());
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".into());
    let mut cmd = CommandBuilder::new(&shell);
    // Shell de inicio de sesión: carga PATH, SUDO_ASKPASS y el resto de la configuración.
    cmd.arg("-l");
    if let Some(p) = &programa {
        cmd.arg("-c");
        cmd.arg(format!("exec {p}"));
    }
    cmd.cwd(&carpeta);
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    cmd.env("PANDACOLMENA_AGENTE", id.to_string());
    for (k, v) in &variables {
        cmd.env(k, v);
    }
    for v in ["ZELLIJ", "ZELLIJ_PANE_ID", "ZELLIJ_SESSION_NAME", "CLAUDECODE", "KITTY_WINDOW_ID"] {
        cmd.env_remove(v);
    }

    let par = native_pty_system()
        .openpty(tam(120, 36))
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    let hijo = par.slave.spawn_command(cmd).map_err(|e| std::io::Error::other(e.to_string()))?;
    drop(par.slave);
    let mut lector = par.master.try_clone_reader().map_err(|e| std::io::Error::other(e.to_string()))?;
    let escritor = par.master.take_writer().map_err(|e| std::io::Error::other(e.to_string()))?;

    let nombre = nombre.filter(|n| !n.trim().is_empty()).unwrap_or_else(|| {
        let base = std::path::Path::new(&carpeta)
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "inicio".into());
        format!("{} · {}", tipo.nombre(), base)
    });
    let ahora = proto::ahora();
    let info = Agente {
        id,
        nombre,
        tipo,
        carpeta: carpeta.clone(),
        modelo: modelo.clone(),
        estado: if matches!(tipo, Tipo::Terminal | Tipo::HackIA) { Estado::Listo } else { Estado::Iniciando },
        permiso: None,
        subagentes: Vec::new(),
        creado: ahora,
        cambio: ahora,
        sesion: sesion.clone().or(reanudar),
        tarea,
        esfuerzo: esfuerzo.clone(),
        titulo: None,
        turnos: 0,
        turno_desde: None,
        tareas: Vec::new(),
        uso: None,
        externo: false,
        pid: None,
        mascota: None,
    };
    {
        let mut d = daemon.lock().unwrap();
        // Al reanudar un guardado se conserva lo suyo: cuándo se creó, su título, quién lo mira
        // y lo que le escribiste mientras despertaba.
        let previo = reusar.and_then(|i| d.agentes.remove(&i));
        if reusar.is_some() && previo.is_none() {
            // Lo cerraste mientras despertaba: no vuelve a aparecer.
            drop(d);
            if let Some(pid) = hijo.process_id() {
                matar(pid);
            }
            return Ok(());
        }
        let mut info = info;
        let (mut suscriptores, mut vistas, mut pendiente, despertando) = (HashSet::new(), HashMap::new(), Vec::new(), previo.is_some());
        if let Some(p) = previo {
            info.creado = p.info.creado;
            info.titulo = p.info.titulo;
            suscriptores = p.suscriptores;
            vistas = p.vistas;
            pendiente = p.pendiente;
        }
        d.agentes.insert(
            id,
            Vivo {
                info,
                escritor: Some(Escritor::nuevo(escritor)),
                pantalla: std::num::NonZeroU16::new(36)
                    .zip(std::num::NonZeroU16::new(120))
                    .map(|(f, c)| vt100::Parser::new(f, c, 0)),
                master: Some(par.master),
                hijo: Some(hijo),
                historial: VecDeque::with_capacity(64 * 1024),
                suscriptores,
                tareas_pendientes: VecDeque::new(),
                tamano: (120, 36),
                vistas,
                quitar_al_salir: false,
                finalizado: false,
                lanzado: Some(proto::ahora()),
                despertando,
                pendiente: std::mem::take(&mut pendiente),
                leido: None,
            },
        );
        d.difundir();
    }

    // Modelo de OpenCode: la interfaz no tiene flag, se fija por la API cuando la sesión existe.
    if let Some((s, m)) = modelo_pendiente {
        opencode::fijar_modelo_luego(s, m);
    }

    // hackia no recibe la tarea como argumento: se escribe cuando aparece su prompt («»»).
    if let Some(t) = tarea_hackia {
        let d = daemon.clone();
        thread::spawn(move || {
            for _ in 0..600 {
                thread::sleep(std::time::Duration::from_millis(200));
                let mut g = d.lock().unwrap();
                let Some(a) = g.agentes.get_mut(&id) else { return };
                let listo = {
                    let h: Vec<u8> = a.historial.iter().rev().take(400).rev().copied().collect();
                    String::from_utf8_lossy(&h).contains("» ")
                };
                if listo {
                    if let Some(mut w) = a.escritor.clone() {
                        drop(g);
                        let _ = w.write_all(t.replace('\n', " ").as_bytes());
                        thread::sleep(std::time::Duration::from_millis(80));
                        let _ = w.write_all(b"\r");
                    }
                    return;
                }
            }
        });
    }

    // Lector de la terminal: guarda el historial y lo reparte a quien esté mirando.
    let d = daemon.clone();
    thread::spawn(move || {
        let mut buf = vec![0u8; 32 * 1024];
        loop {
            match lector.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let mut g = d.lock().unwrap();
                    let Some(a) = g.agentes.get_mut(&id) else { break };
                    a.historial.extend(&buf[..n]);
                    if let Some(p) = a.pantalla.as_mut() {
                        p.process(&buf[..n]);
                    }
                    let sobra = a.historial.len().saturating_sub(HISTORIAL);
                    if sobra > 0 {
                        a.historial.drain(..sobra);
                    }
                    let t = proto::trama_datos(id, &buf[..n]);
                    let subs: Vec<u64> = a.suscriptores.iter().copied().collect();
                    for s in subs {
                        g.enviar(s, t.clone());
                    }
                }
            }
        }
        // El proceso terminó (la terminal se cerró): espera su código sin tener el candado tomado.
        let mut codigo = None;
        for _ in 0..50 {
            let r = d.lock().unwrap().agentes.get_mut(&id).and_then(|a| a.hijo.as_mut().map(|h| h.try_wait()));
            match r {
                Some(Ok(Some(st))) => {
                    codigo = Some(st.exit_code() as i32);
                    break;
                }
                Some(Ok(None)) => thread::sleep(std::time::Duration::from_millis(100)),
                _ => break,
            }
        }
        finalizar(&d, id, codigo);
    });
    // Vigilante: si el programa sale pero algún proceso hijo deja la terminal abierta, la terminal
    // nunca da fin de archivo; esto lo detecta igual.
    let d = daemon.clone();
    thread::spawn(move || loop {
        thread::sleep(std::time::Duration::from_secs(1));
        let r = {
            let mut g = d.lock().unwrap();
            match g.agentes.get_mut(&id) {
                None => break,
                Some(a) if a.finalizado => break,
                Some(a) => a.hijo.as_mut().map(|h| h.try_wait()),
            }
        };
        match r {
            Some(Ok(Some(st))) => {
                finalizar(&d, id, Some(st.exit_code() as i32));
                break;
            }
            Some(Ok(None)) => {}
            _ => break,
        }
    });
    Ok(())
}

/// El proceso del agente terminó (una sola vez aunque lo detecten el lector y el vigilante).
fn finalizar(d: &Compartido, id: u32, codigo: Option<i32>) {
    let mut g = d.lock().unwrap();
    let Some(a) = g.agentes.get_mut(&id) else { return };
    if a.finalizado || a.hijo.is_none() {
        return;
    }
    a.finalizado = true;
    if a.quitar_al_salir {
        g.agentes.remove(&id);
    } else {
        g.cambiar_estado(id, Estado::Terminado { codigo });
    }
    g.difundir();
}

/// Aprobar o rechazar el permiso pendiente.
fn responder(daemon: &Compartido, id: u32, aprobar: bool, siempre: bool) {
    let (tipo, sesion, permiso) = {
        let d = daemon.lock().unwrap();
        let Some(a) = d.agentes.get(&id) else { return };
        (a.info.tipo, a.info.sesion.clone(), a.info.permiso.clone())
    };
    match tipo {
        // Claude Code: el diálogo está en su terminal; la opción marcada es «Sí» y la segunda,
        // «Sí, y no volver a preguntar».
        Tipo::Claude => {
            let mut d = daemon.lock().unwrap();
            let teclas: &[u8] = if !aprobar { b"\x1b" } else if siempre { b"\x1b[B\r" } else { b"\r" };
            d.escribir(id, teclas);
            d.cambiar_estado(id, Estado::Trabajando);
            d.difundir();
        }
        Tipo::OpenCode => {
            let decision = if !aprobar { "reject" } else if siempre { "always" } else { "once" };
            let d = daemon.clone();
            thread::spawn(move || {
                // El pedido que se conoce; si no hay (otro evento lo borró), se le pregunta a
                // OpenCode cuáles esperan respuesta en la sesión.
                let s = permiso.as_ref().and_then(|p| p.sesion.clone()).or(sesion);
                let Some(s) = s else { return };
                let mut ids: Vec<String> = permiso.and_then(|p| p.id).into_iter().collect();
                if ids.is_empty() {
                    ids = opencode::permisos_pendientes(&s);
                }
                if ids.is_empty() {
                    d.lock().unwrap().avisar(id, "No hay ningún permiso pendiente".into(), "OpenCode no tiene pedidos esperando respuesta en esta sesión".into());
                    return;
                }
                for pid in ids {
                    if let Err(e) = opencode::responder(&s, &pid, decision) {
                        eprintln!("pandacolmenad: no se pudo responder el permiso {pid} de {s}: {e}");
                        d.lock().unwrap().avisar(id, "No se pudo responder el permiso".into(), e);
                    }
                }
            });
        }
        Tipo::Terminal | Tipo::HackIA => {}
    }
}

fn texto(v: &Value, clave: &str) -> String {
    v.get(clave).and_then(Value::as_str).unwrap_or_default().to_string()
}

/// Resumen corto de lo que pide una herramienta (para el aviso y la barra de permiso).
fn resumen_herramienta(evento: &Value) -> (String, String) {
    let herramienta = texto(evento, "tool_name");
    let entrada = evento.get("tool_input").cloned().unwrap_or(Value::Null);
    let detalle = ["command", "file_path", "path", "url", "pattern", "description", "prompt"]
        .iter()
        .find_map(|k| entrada.get(*k).and_then(Value::as_str).map(str::to_string))
        .unwrap_or_default();
    let detalle: String = detalle.chars().take(160).collect();
    (herramienta, detalle)
}

/// Traduce un hook de Claude Code a estado del agente.
fn hook_claude(d: &mut Daemon, id: u32, ev: &Value) {
    let nuevo = {
        let Some(a) = d.agentes.get_mut(&id) else { return };
        if a.info.tipo != Tipo::Claude {
            return;
        }
        let dentro_de_subagente = ev.get("agent_id").is_some();
        if let Some(s) = ev.get("session_id").and_then(Value::as_str) {
            if !dentro_de_subagente {
                a.info.sesion = Some(s.to_string());
            }
        }
        if let Some(e) = ev.pointer("/effort/level").and_then(Value::as_str) {
            a.info.esfuerzo = Some(e.to_string());
        }
        if let Some(t) = ev.get("session_title").and_then(Value::as_str).filter(|t| !t.is_empty()) {
            a.info.titulo = Some(t.to_string());
        }
        // Lista de tareas (TodoWrite): la entrada trae la lista completa.
        if texto(ev, "tool_name") == "TodoWrite" && !dentro_de_subagente {
            if let Some(l) = ev.pointer("/tool_input/todos").and_then(Value::as_array) {
                a.info.tareas = l
                    .iter()
                    .map(|t| Tarea { texto: texto(t, "content"), estado: texto(t, "status") })
                    .collect();
            }
        }
        match texto(ev, "hook_event_name").as_str() {
            "SessionStart" => {
                if let Some(m) = ev.get("model").and_then(Value::as_str) {
                    a.info.modelo = Some(m.to_string());
                }
                Some(Estado::Listo)
            }
            "PostModelSwitch" => {
                let m = texto(ev, "to_model");
                if !m.is_empty() {
                    a.info.modelo = Some(m);
                }
                None
            }
            "UserPromptSubmit" => {
                // Turno nuevo: se olvidan los subagentes ya terminados.
                a.info.subagentes.retain(|s| s.activo);
                a.info.turnos += 1;
                a.info.turno_desde = Some(proto::ahora());
                Some(Estado::Trabajando)
            }
            "PreToolUse" => {
                let h = texto(ev, "tool_name");
                if h == "Agent" || h == "Task" {
                    let entrada = ev.get("tool_input").cloned().unwrap_or(Value::Null);
                    a.tareas_pendientes
                        .push_back((texto(&entrada, "subagent_type"), texto(&entrada, "description")));
                }
                (!dentro_de_subagente).then_some(Estado::Trabajando)
            }
            "PostToolUse" | "PostToolUseFailure" | "PermissionDenied" => {
                (!dentro_de_subagente || a.info.estado == Estado::Permiso).then_some(Estado::Trabajando)
            }
            "PermissionRequest" => {
                let (accion, detalle) = resumen_herramienta(ev);
                a.info.permiso = Some(Permiso { id: None, sesion: None, accion, detalle });
                Some(Estado::Permiso)
            }
            "Notification" => match texto(ev, "notification_type").as_str() {
                "permission_prompt" => {
                    if a.info.permiso.is_none() {
                        a.info.permiso = Some(Permiso {
                            id: None,
                            sesion: None,
                            accion: "Permiso".into(),
                            detalle: texto(ev, "message"),
                        });
                    }
                    Some(Estado::Permiso)
                }
                "elicitation_dialog" | "agent_needs_input" => Some(Estado::Pregunta),
                "idle_prompt" => Some(Estado::Listo),
                _ => None,
            },
            "SubagentStart" => {
                let agente_id = texto(ev, "agent_id");
                let tipo = texto(ev, "agent_type");
                let pos = a.tareas_pendientes.iter().position(|(t, _)| t == &tipo || t.is_empty());
                let descripcion = pos
                    .and_then(|p| a.tareas_pendientes.remove(p))
                    .map(|(_, desc)| desc)
                    .unwrap_or_default();
                a.info.subagentes.retain(|s| s.id != agente_id);
                a.info.subagentes.push(Subagente { id: agente_id, tipo, descripcion, activo: true });
                None
            }
            "SubagentStop" => {
                let agente_id = texto(ev, "agent_id");
                if let Some(s) = a.info.subagentes.iter_mut().find(|s| s.id == agente_id) {
                    s.activo = false;
                }
                None
            }
            "Stop" if !dentro_de_subagente => {
                for s in a.info.subagentes.iter_mut() {
                    s.activo = false;
                }
                Some(Estado::Listo)
            }
            _ => None,
        }
    };
    if let Some(e) = nuevo {
        d.cambiar_estado(id, e);
    }
}

fn tiempo(seg: u64) -> String {
    match seg {
        s if s < 60 => format!("{s} s"),
        s if s < 3600 => format!("{} min {} s", s / 60, s % 60),
        s => format!("{} h {} min", s / 3600, (s % 3600) / 60),
    }
}

/// Id del agente al que va un hook o una statusline: el de PandaColmena, o una sesión externa.
fn resolver(d: &mut Daemon, agente: u32, datos: &Value, pid: Option<u32>) -> Option<u32> {
    if agente != 0 {
        // Con «exec», el proceso del agente ES claude: si el pid no coincide, el aviso viene de
        // otro claude que corre dentro del agente y se trata como una sesión externa.
        let propio = d.agentes.get(&agente).and_then(|a| a.hijo.as_ref()).and_then(|h| h.process_id());
        match (pid, propio) {
            (Some(p), Some(q)) if p != q => {}
            _ => return d.agentes.contains_key(&agente).then_some(agente),
        }
    }
    let sesion = datos.get("session_id").and_then(Value::as_str)?;
    // Los subagentes comparten session_id con su sesión: no crean agentes aparte.
    let cwd = datos
        .get("cwd")
        .or(datos.pointer("/workspace/current_dir"))
        .and_then(Value::as_str)
        .unwrap_or("~")
        .to_string();
    d.externo(sesion, pid?, &cwd)
}

fn num(v: &Value, ruta: &str) -> Option<f64> {
    v.pointer(ruta).and_then(Value::as_f64)
}

/// Uso, contexto, costo, modelo y effort desde el JSON de la statusline. Devuelve si cambió algo.
fn aplicar_statusline(d: &mut Daemon, id: u32, v: &Value) -> bool {
    let Some(a) = d.agentes.get_mut(&id) else { return false };
    // Un claude que corre dentro de una terminal no le pone modelo ni uso a la terminal.
    if a.info.tipo != Tipo::Claude {
        return false;
    }
    let antes = a.info.clone();
    let uso = Uso {
        contexto_pct: num(v, "/context_window/used_percentage"),
        costo_usd: num(v, "/cost/total_cost_usd"),
        cinco_h_pct: num(v, "/rate_limits/five_hour/used_percentage"),
        cinco_h_renueva: num(v, "/rate_limits/five_hour/resets_at").map(|x| x as u64),
        siete_d_pct: num(v, "/rate_limits/seven_day/used_percentage"),
        siete_d_renueva: num(v, "/rate_limits/seven_day/resets_at").map(|x| x as u64),
    };
    // La statusline a veces llega sin los límites: se conservan los últimos conocidos.
    let previo = a.info.uso.clone().unwrap_or_default();
    a.info.uso = Some(Uso {
        cinco_h_pct: uso.cinco_h_pct.or(previo.cinco_h_pct),
        cinco_h_renueva: uso.cinco_h_renueva.or(previo.cinco_h_renueva),
        siete_d_pct: uso.siete_d_pct.or(previo.siete_d_pct),
        siete_d_renueva: uso.siete_d_renueva.or(previo.siete_d_renueva),
        ..uso
    });
    if let Some(u) = &a.info.uso {
        crate::extras::registrar_uso(u);
    }
    if let Some(m) = v.pointer("/model/display_name").or(v.pointer("/model/id")).and_then(Value::as_str) {
        a.info.modelo = Some(m.to_string());
    }
    if let Some(e) = v.pointer("/effort/level").and_then(Value::as_str) {
        a.info.esfuerzo = Some(e.to_string());
    }
    if let Some(t) = v.get("session_name").and_then(Value::as_str).filter(|t| !t.is_empty()) {
        a.info.titulo = Some(t.to_string());
    }
    a.info != antes
}

/// Vuelve a preguntar el Pokémon de cada sesión de Claude (tras cambiar la mascota) y avisa.
fn refrescar_mascotas(daemon: &Compartido) {
    let sesiones: Vec<(u32, String)> = {
        let d = daemon.lock().unwrap();
        d.agentes
            .values()
            .filter(|a| a.info.tipo == Tipo::Claude)
            .filter_map(|a| a.info.sesion.clone().map(|s| (a.info.id, s)))
            .collect()
    };
    let nuevas: Vec<(u32, Option<Mascota>)> =
        sesiones.into_iter().map(|(id, s)| (id, mascota_de(&s).flatten())).collect();
    let mut d = daemon.lock().unwrap();
    for (id, m) in nuevas {
        if let Some(a) = d.info_mut(id) {
            a.mascota = m;
        }
    }
    d.difundir();
}

/// Pokémon de la mascota para una sesión, según el programa `mascota` (None afuera: no está
/// instalado; Some(None): está oculta).
fn mascota_de(sesion: &str) -> Option<Option<Mascota>> {
    let home = std::env::var("HOME").ok()?;
    let salida = std::process::Command::new(format!("{home}/.local/bin/mascota")).args(["elegido", sesion]).output().ok()?;
    let v: Value = serde_json::from_slice(&salida.stdout).ok()?;
    if v.get("oculta").and_then(Value::as_bool).unwrap_or(false) {
        return Some(None);
    }
    Some(Some(Mascota {
        num: v.get("num")?.as_u64()? as u32,
        shiny: v.get("shiny").and_then(Value::as_bool).unwrap_or(false),
        nombre: texto(&v, "nombre"),
    }))
}

/// Si la conversación de Claude tiene un nombre nuevo puesto con /rename, pasa a ser el nombre del
/// agente. Lee solo lo que se agregó desde la última vez. Claude Code repite cada tanto el nombre que
/// ya tenía: eso no pisa un nombre puesto desde la app; solo un nombre distinto lo cambia.
fn revisar_nombre(d: &mut Daemon, id: u32, ruta: Option<&str>) -> bool {
    use std::io::{Seek, SeekFrom};
    let Some(a) = d.agentes.get_mut(&id) else { return false };
    if a.info.tipo != Tipo::Claude {
        return false;
    }
    let ruta = match ruta.filter(|r| !r.is_empty()) {
        Some(r) => r.to_string(),
        None => match &a.info.sesion {
            Some(s) => format!("{}/{}.jsonl", carpeta_proyecto(&a.info.carpeta), s),
            None => return false,
        },
    };
    let (mut desde, mut visto) = match &a.leido {
        Some((r, n, v)) if *r == ruta => (*n, v.clone()),
        _ => (0, None),
    };
    let Ok(mut f) = std::fs::File::open(&ruta) else { return false };
    let largo = f.metadata().map(|m| m.len()).unwrap_or(0);
    // La primera vez se lee solo el final (Claude Code repite su nombre cada tanto): una conversación
    // de cientos de MB no congela al daemon mientras tiene el candado.
    if desde == 0 && largo > 512 * 1024 {
        desde = largo - 512 * 1024;
    }
    if largo <= desde || f.seek(SeekFrom::Start(desde)).is_err() {
        return false;
    }
    let mut buf = Vec::new();
    if f.take(largo - desde).read_to_end(&mut buf).is_err() {
        return false;
    }
    let fin = buf.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    let mut cambio = false;
    for linea in buf[..fin].split(|&b| b == b'\n') {
        if !linea.windows(14).any(|w| w == b"\"custom-title\"") {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<Value>(linea) else { continue };
        if texto(&v, "type") != "custom-title" {
            continue;
        }
        let t = texto(&v, "customTitle").split_whitespace().collect::<Vec<_>>().join(" ");
        if !t.is_empty() && visto.as_deref() != Some(t.as_str()) {
            visto = Some(t.clone());
            if a.info.nombre != t {
                a.info.nombre = t.clone();
                a.info.titulo = Some(t);
                cambio = true;
            }
        }
    }
    a.leido = Some((ruta, desde + fin as u64, visto));
    cambio
}

/// Archivo de la conversación de una sesión de Claude Code.
pub fn transcripcion(carpeta: &str, sesion: &str) -> String {
    format!("{}/{}.jsonl", carpeta_proyecto(carpeta), sesion)
}

impl Daemon {
    /// La ruta que informó la propia sesión (statusline o hooks), o la calculada desde su carpeta
    /// (una sesión abierta fuera puede estar trabajando en otra carpeta que donde empezó).
    pub fn transcripcion_de(&self, id: u32) -> Option<String> {
        let a = self.agentes.get(&id)?;
        if let Some((ruta, _, _)) = &a.leido {
            if a.info.sesion.as_deref().is_some_and(|s| ruta.contains(s)) {
                return Some(ruta.clone());
            }
        }
        Some(transcripcion(&a.info.carpeta, a.info.sesion.as_deref()?))
    }
}

/// Carpeta donde Claude Code guarda las conversaciones de un proyecto.
fn carpeta_proyecto(carpeta: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    let slug: String = carpeta.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    format!("{home}/.claude/projects/{slug}")
}

/// Título de una conversación guardada: el último título puesto, o el primer mensaje.
pub fn titulo_sesion(ruta: &std::path::Path) -> String {
    use std::io::BufRead;
    let Ok(f) = std::fs::File::open(ruta) else { return String::new() };
    let mut primero = String::new();
    let mut titulo = String::new();
    let mut hay_custom = false;
    for linea in std::io::BufReader::new(f).lines().take(4000).map_while(Result::ok) {
        let Ok(v) = serde_json::from_str::<Value>(&linea) else { continue };
        match v.get("type").and_then(Value::as_str) {
            Some("custom-title") => {
                titulo = texto(&v, "customTitle");
                hay_custom = true;
            }
            Some("ai-title") if !hay_custom => titulo = texto(&v, "aiTitle"),
            Some("summary") if titulo.is_empty() => titulo = texto(&v, "summary"),
            Some("user") if primero.is_empty() => {
                let c = v.pointer("/message/content");
                primero = c
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| c.and_then(Value::as_array).and_then(|a| a.iter().find_map(|x| x.get("text").and_then(Value::as_str)).map(str::to_string)))
                    .unwrap_or_default();
            }
            _ => {}
        }
    }
    let t = if titulo.is_empty() { primero } else { titulo };
    t.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(70).collect()
}

fn detalles(carpeta: &str) -> Detalles {
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(carpeta)
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
    };
    let rama = git(&["rev-parse", "--abbrev-ref", "HEAD"]).map(|s| s.trim().to_string());
    let archivos = git(&["status", "--porcelain"])
        .map(|s| s.lines().take(60).map(str::to_string).collect())
        .unwrap_or_default();
    let mut sesiones: Vec<(u64, std::path::PathBuf)> = std::fs::read_dir(carpeta_proyecto(carpeta))
        .map(|r| {
            r.filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
                .filter_map(|p| {
                    let t = p.metadata().ok()?.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
                    Some((t, p))
                })
                .collect()
        })
        .unwrap_or_default();
    sesiones.sort_by(|a, b| b.0.cmp(&a.0));
    let sesiones = sesiones
        .into_iter()
        .take(12)
        .map(|(fecha, p)| SesionReciente {
            id: p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
            titulo: titulo_sesion(&p),
            fecha,
        })
        .collect();
    Detalles { rama, archivos, sesiones }
}

/// Pendientes de `mem` (los que vencen primero arriba).
fn pendientes() -> Vec<Pendiente> {
    let home = std::env::var("HOME").unwrap_or_default();
    let db = std::env::var("MEM_DB").unwrap_or_else(|_| format!("{home}/.local/share/mem/memory.db"));
    let consulta = "SELECT id, titulo, prioridad, vence, estado FROM pedidos \
        WHERE estado IN ('pendiente','en_progreso') \
        ORDER BY vence IS NULL, vence, CASE prioridad WHEN 'urgente' THEN 0 WHEN 'alta' THEN 1 \
        WHEN 'normal' THEN 2 ELSE 3 END, id LIMIT 30";
    let Ok(o) = std::process::Command::new("sqlite3").args(["-json", &db, consulta]).output() else {
        return Vec::new();
    };
    let v: Value = serde_json::from_slice(&o.stdout).unwrap_or(Value::Array(Vec::new()));
    v.as_array()
        .map(|l| {
            l.iter()
                .map(|p| Pendiente {
                    id: p["id"].as_i64().unwrap_or(0),
                    titulo: texto(p, "titulo"),
                    prioridad: texto(p, "prioridad"),
                    vence: p["vence"].as_str().map(str::to_string),
                    estado: texto(p, "estado"),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Manda un archivo o carpeta a la papelera del escritorio (`~/.local/share/Trash`, estándar
/// freedesktop: se ve y se recupera desde Dolphin). A diferencia de `gio trash`, funciona aunque
/// esté en otro sistema de archivos: en ese caso copia y luego borra el original.
fn a_la_papelera(ruta: &std::path::Path) -> std::io::Result<()> {
    use std::fs;
    if !ruta.exists() {
        return Err(std::io::Error::other(format!("{} no existe", ruta.display())));
    }
    let home = std::env::var("HOME").map_err(std::io::Error::other)?;
    let papelera = std::path::PathBuf::from(std::env::var("XDG_DATA_HOME").unwrap_or(format!("{home}/.local/share")))
        .join("Trash");
    fs::create_dir_all(papelera.join("files"))?;
    fs::create_dir_all(papelera.join("info"))?;
    let nombre = ruta.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "archivo".into());
    let mut destino_nombre = nombre.clone();
    let mut n = 1;
    while papelera.join("files").join(&destino_nombre).exists() || papelera.join("info").join(format!("{destino_nombre}.trashinfo")).exists() {
        n += 1;
        destino_nombre = format!("{nombre}.{n}");
    }
    let absoluta = fs::canonicalize(ruta)?;
    let codificada: String = absoluta
        .to_string_lossy()
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    let fecha = std::process::Command::new("date")
        .arg("+%Y-%m-%dT%H:%M:%S")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    let info = papelera.join("info").join(format!("{destino_nombre}.trashinfo"));
    fs::write(&info, format!("[Trash Info]\nPath={codificada}\nDeletionDate={fecha}\n"))?;
    let destino = papelera.join("files").join(&destino_nombre);
    let movido = fs::rename(ruta, &destino).or_else(|_| copiar_y_borrar(ruta, &destino));
    if movido.is_err() {
        let _ = fs::remove_file(&info);
    }
    movido
}

fn copiar_y_borrar(origen: &std::path::Path, destino: &std::path::Path) -> std::io::Result<()> {
    use std::fs;
    if origen.is_dir() {
        fs::create_dir_all(destino)?;
        for e in fs::read_dir(origen)? {
            let e = e?;
            copiar_y_borrar(&e.path(), &destino.join(e.file_name()))?;
        }
        fs::remove_dir(origen)
    } else {
        fs::copy(origen, destino)?;
        fs::remove_file(origen)
    }
}

/// Al arrancar: los agentes que estaban abiertos cuando se apagó el equipo vuelven como «Guardado».
pub fn restaurar(d: &mut Daemon) {
    let lista = crate::persistencia::leer();
    for g in &lista {
        let info = Agente {
            id: g.id,
            nombre: g.nombre.clone(),
            tipo: g.tipo,
            carpeta: g.carpeta.clone(),
            modelo: g.modelo.clone(),
            estado: Estado::Dormido,
            permiso: None,
            subagentes: Vec::new(),
            creado: g.creado,
            cambio: proto::ahora(),
            sesion: g.sesion.clone(),
            tarea: None,
            esfuerzo: g.esfuerzo.clone(),
            titulo: g.titulo.clone(),
            turnos: 0,
            turno_desde: None,
            tareas: Vec::new(),
            uso: None,
            externo: false,
            pid: None,
            mascota: None,
        };
        d.agentes.insert(
            g.id,
            Vivo {
                info,
                escritor: None,
                pantalla: None,
                master: None,
                hijo: None,
                historial: VecDeque::new(),
                suscriptores: HashSet::new(),
                tareas_pendientes: VecDeque::new(),
                tamano: (0, 0),
                vistas: HashMap::new(),
                quitar_al_salir: false,
                finalizado: false,
                lanzado: None,
                despertando: false,
                pendiente: Vec::new(),
                leido: None,
            },
        );
        d.siguiente = d.siguiente.max(g.id + 1);
    }
    *d.guardado.borrow_mut() = lista;
}

/// Alias de modelo que entiende `claude --model` (la statusline guarda el nombre para mostrar).
fn alias_claude(m: &str) -> bool {
    ["opus", "sonnet", "haiku", "fable"].contains(&m) || m.starts_with("claude-")
}

/// Reanuda un agente guardado en su misma conversación (mismo id, mismo lugar en la lista). Lo
/// que se le escribió mientras dormía se le entrega cuando termina de cargar.
pub fn despertar(daemon: &Compartido, id: u32) -> std::io::Result<()> {
    let info = {
        let mut d = daemon.lock().unwrap();
        let Some(a) = d.agentes.get_mut(&id) else { return Ok(()) };
        if a.info.estado != Estado::Dormido || a.despertando {
            return Ok(());
        }
        a.despertando = true;
        a.info.clone()
    };
    let modelo = match info.tipo {
        Tipo::Claude => info.modelo.filter(|m| alias_claude(m)),
        Tipo::HackIA => info.modelo,
        _ => None,
    };
    let r = crear_en(daemon, Some(id), info.tipo, info.carpeta, Some(info.nombre), modelo, None, info.sesion, info.esfuerzo);
    if r.is_err() {
        if let Some(a) = daemon.lock().unwrap().agentes.get_mut(&id) {
            a.despertando = false;
        }
        return r;
    }
    // Listo para recibir: ya mostró algo y lleva un rato sin cambiar.
    let d = daemon.clone();
    thread::spawn(move || {
        let (mut largo, mut quieto) = (0usize, 0u32);
        for _ in 0..100 {
            thread::sleep(std::time::Duration::from_millis(300));
            let n = d.lock().unwrap().agentes.get(&id).map(|a| a.historial.len()).unwrap_or(0);
            if n > 0 && n == largo {
                quieto += 1;
                if quieto >= 5 {
                    break;
                }
            } else {
                quieto = 0;
                largo = n;
            }
        }
        let mut g = d.lock().unwrap();
        let Some(a) = g.agentes.get_mut(&id) else { return };
        let pendiente = std::mem::take(&mut a.pendiente);
        a.despertando = false;
        if let Some(w) = a.escritor.as_mut() {
            // Texto y Enter por separado (como al escribir a mano).
            let (texto, enter) = match pendiente.last() {
                Some(b'\r') => (&pendiente[..pendiente.len() - 1], true),
                _ => (&pendiente[..], false),
            };
            let _ = w.write_all(texto);
            let _ = w.flush();
            if enter {
                drop(g);
                thread::sleep(std::time::Duration::from_millis(120));
                let mut g = d.lock().unwrap();
                if let Some(w) = g.agentes.get_mut(&id).and_then(|a| a.escritor.as_mut()) {
                    let _ = w.write_all(b"\r");
                    let _ = w.flush();
                }
            }
        }
    });
    Ok(())
}

/// Lo que escribe una pantalla. A un agente guardado se le reanuda y se le entrega al despertar.
pub fn datos(daemon: &Compartido, conexion: u64, id: u32, bytes: &[u8]) {
    let despertar_ahora = {
        let mut d = daemon.lock().unwrap();
        let Some(a) = d.agentes.get_mut(&id) else { return };
        if a.info.estado == Estado::Dormido || a.despertando {
            a.pendiente.extend_from_slice(bytes);
            a.info.estado == Estado::Dormido && !a.despertando
        } else {
            d.escribir_desde(conexion, id, bytes);
            false
        }
    };
    if despertar_ahora {
        let d = daemon.clone();
        thread::spawn(move || {
            if let Err(e) = despertar(&d, id) {
                d.lock().unwrap().enviar(conexion, proto::trama_json(&Servidor::Error { texto: format!("no se pudo reanudar: {e}") }));
            }
        });
    }
}

impl Daemon {
    /// Lo que muestra ahora la terminal del agente, sin espacios sobrantes.
    pub fn pantalla_de(&self, id: u32) -> Option<String> {
        let a = self.agentes.get(&id)?;
        let texto = a.pantalla.as_ref()?.screen().contents();
        let lineas: Vec<&str> = texto.lines().map(str::trim_end).collect();
        let ini = lineas.iter().position(|l| !l.is_empty()).unwrap_or(0);
        let fin = lineas.iter().rposition(|l| !l.is_empty()).map_or(0, |i| i + 1);
        Some(lineas.get(ini..fin).unwrap_or(&[]).join("\n"))
    }
}
