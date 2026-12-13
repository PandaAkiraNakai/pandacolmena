//! Agentes guardados: la lista de agentes abiertos se escribe en
//! `~/.local/state/pandacolmena/agentes.json` cada vez que cambia. Si el equipo se apaga o el
//! daemon se reinicia, vuelven como «Guardado» (`Estado::Dormido`) y se reanudan solos, en su
//! misma conversación, al abrirlos o al escribirles.
//!
//! Para que apagar no los borre, el servicio usa `KillMode=mixed`: systemd detiene primero al
//! daemon y recién después a los agentes, así el daemon nunca los ve terminar uno a uno.
//! Un agente que cierras tú (botón o `/exit`) sí sale de la lista.

use pandacolmena_proto::{Agente, Estado, Tipo};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Guardado {
    pub id: u32,
    pub nombre: String,
    pub tipo: Tipo,
    pub carpeta: String,
    pub modelo: Option<String>,
    pub sesion: Option<String>,
    pub esfuerzo: Option<String>,
    pub titulo: Option<String>,
    pub creado: u64,
}

fn ruta() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/state"));
    base.join("pandacolmena/agentes.json")
}

/// Lo que se guarda de un agente (las sesiones abiertas fuera y los que ya terminaron, no).
pub fn de(a: &Agente) -> Option<Guardado> {
    if a.externo || matches!(a.estado, Estado::Terminado { .. }) {
        return None;
    }
    Some(Guardado {
        id: a.id,
        nombre: a.nombre.clone(),
        tipo: a.tipo,
        carpeta: a.carpeta.clone(),
        modelo: a.modelo.clone(),
        sesion: a.sesion.clone(),
        esfuerzo: a.esfuerzo.clone(),
        titulo: a.titulo.clone(),
        creado: a.creado,
    })
}

pub fn leer() -> Vec<Guardado> {
    std::fs::read_to_string(ruta()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// Escritura atómica (archivo temporal y renombrar): un corte a mitad no lo deja roto.
pub fn escribir(lista: &[Guardado]) {
    let r = ruta();
    if let Some(d) = r.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = r.with_extension("json.tmp");
    if let Ok(t) = serde_json::to_string_pretty(lista) {
        if std::fs::write(&tmp, t).is_ok() {
            let _ = std::fs::rename(&tmp, &r);
        }
    }
}
