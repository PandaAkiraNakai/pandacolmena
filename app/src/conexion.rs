//! Conexiones con los daemons: el local por su socket y los remotos por `ssh <host> pandacolmenad puente`.
//! Cada conexión tiene un hilo lector (manda eventos a la interfaz) y uno escritor; si se cae,
//! se reconecta sola cada pocos segundos.

use pandacolmena_proto::{self as proto, Cliente, Servidor, Trama};
use std::io::{BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct Maquina {
    pub nombre: String,
    /// `None` = este equipo; `Some(host)` = por ssh.
    pub ssh: Option<String>,
}

pub enum Evento {
    Conectada(usize, String),
    Caida(usize, String),
    Mensaje(usize, Servidor),
    Datos(usize, u32, Vec<u8>),
}

#[derive(Clone)]
pub struct Enlace {
    tx: mpsc::Sender<Vec<u8>>,
}

impl Enlace {
    pub fn enviar(&self, msg: &Cliente) {
        let _ = self.tx.send(proto::trama_json(msg));
    }
    pub fn datos(&self, id: u32, bytes: &[u8]) {
        let _ = self.tx.send(proto::trama_datos(id, bytes));
    }
}

/// Lee `~/.config/pandacolmena/maquinas` (líneas `Nombre = local` o `Nombre = ssh:host`).
/// Si no existe, lo crea solo con este equipo y un ejemplo de cómo sumar otro por ssh.
pub fn maquinas() -> Vec<Maquina> {
    let home = std::env::var("HOME").unwrap_or_default();
    let ruta = format!("{home}/.config/pandacolmena/maquinas");
    let txt = std::fs::read_to_string(&ruta).unwrap_or_else(|_| {
        let por_defecto = "# Una línea por equipo: Nombre = local | ssh:<host de ~/.ssh/config>\n\
                           Este equipo = local\n\
                           # Otro = ssh:otro-equipo\n";
        let _ = std::fs::create_dir_all(format!("{home}/.config/pandacolmena"));
        let _ = std::fs::write(&ruta, por_defecto);
        por_defecto.to_string()
    });
    txt.lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .map(|(n, d)| {
            let d = d.trim();
            Maquina {
                nombre: n.trim().to_string(),
                ssh: d.strip_prefix("ssh:").map(|h| h.trim().to_string()),
            }
        })
        .collect()
}

/// Abre la conexión con una máquina y la mantiene viva. Devuelve el enlace para enviarle mensajes.
pub fn conectar(indice: usize, maquina: Maquina, eventos: async_channel::Sender<Evento>) -> Enlace {
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let enlace = Enlace { tx };
    thread::spawn(move || {
        let mut rx = rx;
        loop {
            let r = sesion(indice, &maquina, &eventos, rx);
            rx = r.1;
            let _ = eventos.send_blocking(Evento::Caida(indice, r.0));
            thread::sleep(Duration::from_secs(4));
            // Lo que se encoló mientras estaba caída ya no sirve.
            while rx.try_recv().is_ok() {}
        }
    });
    enlace
}

/// Una conexión hasta que se corta. Devuelve el motivo y el receptor para reutilizarlo.
fn sesion(
    indice: usize,
    maquina: &Maquina,
    eventos: &async_channel::Sender<Evento>,
    rx: mpsc::Receiver<Vec<u8>>,
) -> (String, mpsc::Receiver<Vec<u8>>) {
    let (lector, mut escritor, mut hijo): (Box<dyn Read + Send>, Box<dyn Write + Send>, Option<std::process::Child>) =
        match &maquina.ssh {
            None => match UnixStream::connect(proto::ruta_socket()) {
                Ok(s) => match s.try_clone() {
                    Ok(w) => (Box::new(s), Box::new(w), None),
                    Err(e) => return (e.to_string(), rx),
                },
                Err(_) => return ("pandacolmenad no está corriendo en este equipo".into(), rx),
            },
            Some(host) => {
                let r = Command::new("ssh")
                    .args(["-T", "-o", "BatchMode=yes", "-o", "ServerAliveInterval=15", "-o", "ConnectTimeout=8"])
                    .arg(host)
                    .arg("~/.local/bin/pandacolmenad puente")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn();
                match r {
                    Ok(mut h) => {
                        let (Some(i), Some(o)) = (h.stdin.take(), h.stdout.take()) else {
                            return ("ssh sin tuberías".into(), rx);
                        };
                        (Box::new(o), Box::new(i), Some(h))
                    }
                    Err(e) => return (format!("ssh: {e}"), rx),
                }
            }
        };
    if proto::escribir_json(&mut escritor, &Cliente::Hola { version: proto::VERSION }).is_err() {
        return ("no responde".into(), rx);
    }

    // Escritor: vacía la cola hacia el daemon mientras la conexión viva.
    let (fin_tx, fin_rx) = mpsc::channel::<()>();
    let escritor_h = thread::spawn(move || {
        loop {
            if fin_rx.try_recv().is_ok() {
                break;
            }
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(t) => {
                    if escritor.write_all(&t).and_then(|_| escritor.flush()).is_err() {
                        break;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        rx
    });

    let mut lector = BufReader::with_capacity(256 * 1024, lector);
    let motivo = loop {
        match proto::leer(&mut lector) {
            Ok(Some(Trama::Json(j))) => match serde_json::from_slice::<Servidor>(&j) {
                Ok(Servidor::Bienvenida { maquina: m, .. }) => {
                    let _ = eventos.send_blocking(Evento::Conectada(indice, m));
                }
                Ok(msg) => {
                    let _ = eventos.send_blocking(Evento::Mensaje(indice, msg));
                }
                Err(_) => {}
            },
            Ok(Some(Trama::Datos(id, d))) => {
                let _ = eventos.send_blocking(Evento::Datos(indice, id, d));
            }
            Ok(None) => break "se cerró la conexión".to_string(),
            Err(e) => break e.to_string(),
        }
    };
    let _ = fin_tx.send(());
    if let Some(h) = hijo.as_mut() {
        let _ = h.kill();
        let _ = h.wait();
    }
    let rx = escritor_h.join().unwrap_or_else(|_| mpsc::channel().1);
    (motivo, rx)
}
