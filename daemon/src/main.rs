//! pandacolmenad — el daemon de PandaColmena en cada equipo.
//!
//! - `pandacolmenad`          sirve en `$XDG_RUNTIME_DIR/pandacolmena.sock` (lo arranca systemd --user).
//! - `pandacolmenad puente`   une stdin/stdout con el socket: así la app llega a la torre por `ssh`.
//! - `pandacolmenad hook`     lo llama Claude Code en cada hook; reenvía el evento al daemon.
//!
//! Mantiene vivos los agentes (Claude Code, OpenCode o una terminal) en terminales propias (PTY),
//! guarda lo que muestran para volver a dibujarlo al conectarse, y sigue su estado con los hooks
//! de Claude Code y los eventos del servicio de OpenCode.

mod agentes;
mod extras;
mod persistencia;
mod conversacion;
mod enrutador;
mod locales;
mod opencode;

use pandacolmena_proto::{self as proto, Cliente, Servidor, Trama};
use std::io::{self, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{Arc, Mutex};
use std::thread;

pub type Compartido = Arc<Mutex<agentes::Daemon>>;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let r = match args.get(1).map(String::as_str) {
        None | Some("servir") => servir(),
        Some("puente") => puente(),
        Some("hook") => reenviar(false),
        Some("estado") => reenviar(true),
        Some("-h") | Some("--help") | Some("ayuda") => {
            println!("uso: pandacolmenad [servir|puente|hook|estado]");
            Ok(())
        }
        Some(otro) => Err(io::Error::other(format!("orden desconocida: {otro}"))),
    };
    if let Err(e) = r {
        eprintln!("pandacolmenad: {e}");
        std::process::exit(1);
    }
}

fn servir() -> io::Result<()> {
    let ruta = proto::ruta_socket();
    if UnixStream::connect(&ruta).is_ok() {
        return Err(io::Error::other("ya hay un pandacolmenad corriendo"));
    }
    let _ = std::fs::remove_file(&ruta);
    let escucha = UnixListener::bind(&ruta)?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&ruta, std::fs::Permissions::from_mode(0o600))?;
    }
    let maquina = std::fs::read_to_string("/etc/hostname")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "equipo".into());
    eprintln!("pandacolmenad: escuchando en {} ({maquina})", ruta.display());

    let daemon: Compartido = Arc::new(Mutex::new(agentes::Daemon::new(maquina)));
    // Los agentes que estaban abiertos al apagar el equipo vuelven como «Guardado».
    agentes::restaurar(&mut daemon.lock().unwrap());
    opencode::vigilar(daemon.clone());
    locales::vigilar(daemon.clone());
    // Quita las sesiones externas de Claude que ya se cerraron.
    let d = daemon.clone();
    thread::spawn(move || {
        loop {
            thread::sleep(std::time::Duration::from_secs(10));
            let mut g = d.lock().unwrap();
            if g.limpiar_externos() {
                g.difundir();
            }
        }
    });

    let mut siguiente = 1u64;
    for flujo in escucha.incoming() {
        let Ok(flujo) = flujo else { continue };
        let id = siguiente;
        siguiente += 1;
        let d = daemon.clone();
        thread::spawn(move || {
            if let Err(e) = atender(d.clone(), id, flujo) {
                if e.kind() != io::ErrorKind::BrokenPipe {
                    eprintln!("pandacolmenad: conexión {id}: {e}");
                }
            }
            d.lock().unwrap().desconectar(id);
        });
    }
    Ok(())
}

/// Atiende una conexión: un hilo escribe lo que le encolan y este lee los mensajes.
fn atender(daemon: Compartido, id: u64, flujo: UnixStream) -> io::Result<()> {
    // Cola acotada: si el cliente deja de leer (p. ej. el celular perdió la red sin cerrar la
    // conexión), se llena, se marca para cortar y la conexión se cierra.
    let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(4096);
    let cortar = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut escritor = flujo.try_clone()?;
    let _ = escritor.set_write_timeout(Some(std::time::Duration::from_secs(60)));
    let marca = cortar.clone();
    thread::spawn(move || {
        use std::sync::atomic::Ordering;
        use std::sync::mpsc::RecvTimeoutError;
        loop {
            if marca.load(Ordering::SeqCst) {
                break;
            }
            match rx.recv_timeout(std::time::Duration::from_secs(1)) {
                Ok(trama) => {
                    if escritor.write_all(&trama).is_err() {
                        break;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        let _ = escritor.shutdown(std::net::Shutdown::Both);
    });
    daemon.lock().unwrap().conectar(id, agentes::Conexion { tx, cortar });

    let mut lector = io::BufReader::with_capacity(64 * 1024, flujo);
    while let Some(trama) = proto::leer(&mut lector)? {
        match trama {
            Trama::Datos(agente, bytes) => agentes::datos(&daemon, id, agente, &bytes),
            Trama::Json(j) => match serde_json::from_slice::<Cliente>(&j) {
                Ok(msg) => agentes::manejar(&daemon, id, msg),
                Err(e) => daemon.lock().unwrap().enviar(
                    id,
                    proto::trama_json(&Servidor::Error { texto: format!("mensaje inválido: {e}") }),
                ),
            },
        }
    }
    Ok(())
}

/// `pandacolmenad puente`: copia stdin → socket y socket → stdout hasta que uno se cierre.
fn puente() -> io::Result<()> {
    let flujo = UnixStream::connect(proto::ruta_socket())
        .map_err(|e| io::Error::other(format!("no hay pandacolmenad en este equipo: {e}")))?;
    let mut hacia = flujo.try_clone()?;
    let mut desde = flujo;
    let ida = thread::spawn(move || {
        let _ = io::copy(&mut io::stdin().lock(), &mut hacia);
        let _ = hacia.shutdown(std::net::Shutdown::Write);
    });
    let mut salida = io::stdout().lock();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = desde.read(&mut buf)?;
        if n == 0 {
            break;
        }
        salida.write_all(&buf[..n])?;
        salida.flush()?;
    }
    drop(ida);
    Ok(())
}

/// Proceso de Claude Code del que desciende este (para sesiones abiertas fuera de PandaColmena).
fn pid_de_claude() -> Option<u32> {
    let mut p = std::os::unix::process::parent_id();
    for _ in 0..12 {
        if p <= 1 {
            return None;
        }
        if std::fs::read_to_string(format!("/proc/{p}/comm")).is_ok_and(|c| c.trim() == "claude") {
            return Some(p);
        }
        let st = std::fs::read_to_string(format!("/proc/{p}/status")).ok()?;
        p = st.lines().find_map(|l| l.strip_prefix("PPid:"))?.trim().parse().ok()?;
    }
    None
}

/// `pandacolmenad hook` (cada hook de Claude Code) y `pandacolmenad estado` (su statusline):
/// leen el JSON de stdin y lo reenvían al daemon. Sin daemon salen sin hacer nada, para no
/// frenar a Claude. `estado` no imprime nada: la barra la dibuja el mod de la mascota.
fn reenviar(es_estado: bool) -> io::Result<()> {
    let mut entrada = String::new();
    io::stdin().read_to_string(&mut entrada)?;
    let agente = std::env::var("PANDACOLMENA_AGENTE").ok().and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
    // Siempre el pid del claude que llamó: así el daemon distingue al agente de un claude que
    // corre dentro de él (que hereda PANDACOLMENA_AGENTE).
    let pid = pid_de_claude();
    if agente == 0 && pid.is_none() {
        return Ok(());
    }
    let Ok(datos) = serde_json::from_str::<serde_json::Value>(&entrada) else {
        return Ok(());
    };
    let Ok(mut flujo) = UnixStream::connect(proto::ruta_socket()) else {
        return Ok(());
    };
    let _ = flujo.set_write_timeout(Some(std::time::Duration::from_secs(2)));
    proto::escribir_json(&mut flujo, &Cliente::Hola { version: proto::VERSION })?;
    let msg = if es_estado {
        Cliente::Estado { agente, datos, pid }
    } else {
        Cliente::Hook { agente, evento: datos, pid }
    };
    proto::escribir_json(&mut flujo, &msg)?;
    let _ = flujo.shutdown(std::net::Shutdown::Write);
    Ok(())
}
