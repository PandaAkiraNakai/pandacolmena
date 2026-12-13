//! IA locales (hackia) cargadas en el Ollama de este equipo: se vigila qué modelos ocupan la
//! gráfica para que la app muestre el botón de apagarlos solo cuando hace falta. El embedding de
//! `mem` no cuenta (no es un agente). En un equipo sin Ollama la lista queda vacía.

use crate::Compartido;
use pandacolmena_proto::{self as proto, Servidor, Tipo};
use serde_json::{json, Value};
use std::thread;
use std::time::Duration;

const OLLAMA: &str = "http://127.0.0.1:11434";

fn agente() -> ureq::Agent {
    ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(3))).build().into()
}

/// Modelos cargados ahora en Ollama (sin los de embeddings).
fn cargados() -> Vec<String> {
    let Ok(mut r) = agente().get(&format!("{OLLAMA}/api/ps")).call() else { return Vec::new() };
    let Ok(txt) = r.body_mut().read_to_string() else { return Vec::new() };
    let v: Value = serde_json::from_str(&txt).unwrap_or(Value::Null);
    let mut l: Vec<String> = v
        .get("models")
        .and_then(Value::as_array)
        .map(|m| {
            m.iter()
                .filter_map(|x| x.get("name").and_then(Value::as_str))
                .filter(|n| !n.contains("embed"))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    l.sort();
    l
}

/// Avisa a todos si cambió la lista de modelos cargados.
fn actualizar(daemon: &Compartido) {
    let l = cargados();
    let mut d = daemon.lock().unwrap();
    if d.locales != l {
        d.locales = l;
        d.difundir_locales();
    }
}

pub fn vigilar(daemon: Compartido) {
    thread::spawn(move || loop {
        actualizar(&daemon);
        thread::sleep(Duration::from_secs(4));
    });
}

/// Cierra los agentes HackIA de este equipo y descarga de la gráfica los modelos locales.
pub fn apagar(daemon: &Compartido) {
    {
        let mut d = daemon.lock().unwrap();
        let ids: Vec<u32> = d.agentes.values().filter(|a| a.info.tipo == Tipo::HackIA).map(|a| a.info.id).collect();
        for id in ids {
            d.detener(id);
        }
        d.difundir();
    }
    let d = daemon.clone();
    thread::spawn(move || {
        for m in cargados() {
            let _ = agente()
                .post(&format!("{OLLAMA}/api/generate"))
                .header("Content-Type", "application/json")
                .send(json!({ "model": m, "keep_alive": 0 }).to_string());
        }
        actualizar(&d);
    });
}

pub fn trama(modelos: &[String]) -> Vec<u8> {
    proto::trama_json(&Servidor::Locales { modelos: modelos.to_vec() })
}
