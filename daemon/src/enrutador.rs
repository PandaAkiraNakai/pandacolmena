//! Enrutador de modelos: elige el agente y el modelo según la tarea, al estilo de `auto` de
//! OpenRouter. Un modelo rápido de OpenCode Go clasifica la tarea en una categoría y una tabla
//! (`~/.config/pandacolmena/enrutador.json`, se crea con valores por defecto) dice qué usar para
//! cada una. Si tu uso de Claude (5 horas o 7 días) pasa del límite, lo que no es difícil se
//! desvía a OpenCode Go.

use pandacolmena_proto::{Agente, Tipo};
use serde_json::{json, Value};

const CATEGORIAS: [&str; 6] = ["dificil", "codigo", "simple", "investigacion", "ciberseguridad", "trivial"];

fn por_defecto() -> Value {
    json!({
        "_ayuda": "Enrutador de PandaColmena. clasificador: modelo de OpenCode que lee la tarea. limite_pct: sobre este uso de Claude (5 h o 7 días) se usa 'si_limite'. tipo: claude, opencode o hackia (IA local de ciberseguridad; modelo sec, general, coder, vision o auto); esfuerzo (solo Claude): low, medium, high, xhigh o max.",
        "clasificador": "opencode-go/deepseek-v4.1-flash",
        "limite_pct": 80,
        "categorias": {
            "dificil": { "tipo": "claude", "modelo": "opus", "esfuerzo": "high" },
            "codigo": {
                "tipo": "claude", "modelo": "sonnet", "esfuerzo": "medium",
                "si_limite": { "tipo": "opencode", "modelo": "opencode-go/kimi-k3.1-pro" }
            },
            "simple": { "tipo": "opencode", "modelo": "opencode-go/deepseek-v4-pro" },
            "investigacion": { "tipo": "opencode", "modelo": "opencode-go/kimi-k3.1-pro" },
            "ciberseguridad": { "tipo": "hackia", "modelo": "sec" },
            "trivial": { "tipo": "opencode", "modelo": "opencode-go/deepseek-v4.1-flash" }
        }
    })
}

/// La tabla del enrutador; la primera vez se escribe la de por defecto para que se pueda editar.
pub fn configuracion() -> Value {
    let home = std::env::var("HOME").unwrap_or_default();
    let ruta = format!("{home}/.config/pandacolmena/enrutador.json");
    if let Some(v) = std::fs::read_to_string(&ruta).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
        return v;
    }
    let v = por_defecto();
    let _ = std::fs::create_dir_all(format!("{home}/.config/pandacolmena"));
    let _ = std::fs::write(&ruta, serde_json::to_string_pretty(&v).unwrap_or_default());
    v
}

/// El programa `opencode`: en el PATH o donde lo deja su instalador (el daemon corre en systemd,
/// cuyo PATH no incluye `~/.opencode/bin`).
pub fn opencode() -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    let propio = format!("{home}/.opencode/bin/opencode");
    if std::path::Path::new(&propio).exists() { propio } else { "opencode".into() }
}

pub struct Decision {
    pub tipo: Tipo,
    pub modelo: Option<String>,
    pub esfuerzo: Option<String>,
    /// Para el aviso: «código → Claude sonnet (medium): motivo».
    pub explicacion: String,
}

/// Pide al clasificador la categoría de la tarea (bloquea unos segundos: llamar fuera del hilo de la UI).
pub fn clasificar(cfg: &Value, tarea: &str) -> Result<(String, String), String> {
    let modelo = cfg.get("clasificador").and_then(Value::as_str).unwrap_or("opencode-go/deepseek-v4.1-flash");
    let prompt = format!(
        "Eres el enrutador de una app que lanza agentes de IA para programar. Clasifica la tarea en UNA categoría:\n\
         - dificil: arquitectura, depurar algo complejo, seguridad, refactor grande, razonamiento largo o delicado.\n\
         - codigo: implementar o arreglar algo normal en un proyecto (una función, un componente, un bug acotado).\n\
         - simple: cambios mecánicos o cortos (renombrar, formatear, un script pequeño, configuración, comandos).\n\
         - investigacion: buscar información, leer documentación o código y resumir, comparar opciones.\n\
         - ciberseguridad: pentesting, CTF, análisis de malware, vulnerabilidades o tráfico, hacking ético en laboratorio.\n\
         - trivial: una pregunta corta o un saludo, sin trabajo real.\n\
         Responde SOLO un JSON en una línea: {{\"categoria\":\"...\",\"motivo\":\"máximo 10 palabras en español\"}}\n\
         Tarea: «{tarea}»"
    );
    let dir = std::env::temp_dir();
    let salida = std::process::Command::new(opencode())
        .args(["run", "-m", modelo, &prompt])
        .current_dir(&dir)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("no se pudo correr opencode: {e}"))?;
    let texto = String::from_utf8_lossy(&salida.stdout).to_string() + &String::from_utf8_lossy(&salida.stderr);
    let re = regex::Regex::new(r#"\{[^{}]*"categoria"[^{}]*\}"#).unwrap();
    let j = re
        .find_iter(&texto)
        .filter_map(|m| serde_json::from_str::<Value>(m.as_str()).ok())
        .last()
        .ok_or_else(|| "el clasificador no respondió con una categoría".to_string())?;
    let cat = j.get("categoria").and_then(Value::as_str).unwrap_or("").trim().to_lowercase().replace('í', "i").replace('ó', "o");
    if !CATEGORIAS.contains(&cat.as_str()) {
        return Err(format!("categoría desconocida: {cat}"));
    }
    Ok((cat, j.get("motivo").and_then(Value::as_str).unwrap_or("").to_string()))
}

/// Uso más alto de Claude entre el límite de 5 horas y el de 7 días, según lo último que reportó
/// cualquier agente (los límites son de la cuenta). Un límite ya renovado cuenta como 0.
#[allow(dead_code)] // lo usa la app de escritorio, que comparte este archivo
pub fn uso_claude(agentes: &[Vec<Agente>]) -> f64 {
    let ahora = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let ultimo = agentes
        .iter()
        .flatten()
        .filter(|a| a.uso.as_ref().is_some_and(|u| u.cinco_h_pct.is_some() || u.siete_d_pct.is_some()))
        .max_by_key(|a| a.cambio);
    let Some(u) = ultimo.and_then(|a| a.uso.as_ref()) else { return 0.0 };
    let vigente = |pct: Option<f64>, renueva: Option<u64>| match (pct, renueva) {
        (Some(_), Some(r)) if r <= ahora => 0.0,
        (Some(p), _) => p,
        _ => 0.0,
    };
    vigente(u.cinco_h_pct, u.cinco_h_renueva).max(vigente(u.siete_d_pct, u.siete_d_renueva))
}

pub fn decidir(cfg: &Value, categoria: &str, motivo: &str, uso: f64) -> Decision {
    let limite = cfg.get("limite_pct").and_then(Value::as_f64).unwrap_or(80.0);
    // Una categoría que falte en tu archivo (p. ej. una nueva) usa la de por defecto.
    let base = cfg
        .pointer(&format!("/categorias/{categoria}"))
        .cloned()
        .or_else(|| por_defecto().pointer(&format!("/categorias/{categoria}")).cloned())
        .unwrap_or(Value::Null);
    let alto = uso >= limite;
    let (regla, desviado) = match base.get("si_limite") {
        Some(s) if alto => (s.clone(), true),
        _ => (base, false),
    };
    let tipo = match regla.get("tipo").and_then(Value::as_str) {
        Some("opencode") => Tipo::OpenCode,
        Some("hackia") => Tipo::HackIA,
        _ => Tipo::Claude,
    };
    let modelo = regla.get("modelo").and_then(Value::as_str).map(str::to_string);
    let esfuerzo = (tipo == Tipo::Claude).then(|| regla.get("esfuerzo").and_then(Value::as_str).map(str::to_string)).flatten();
    let nombre_cat = match categoria {
        "dificil" => "difícil",
        "codigo" => "código",
        "investigacion" => "investigación",
        c => c,
    };
    let agente = match tipo {
        Tipo::Claude => "Claude",
        Tipo::HackIA => "HackIA",
        _ => "OpenCode",
    };
    let mut explicacion = format!(
        "{nombre_cat} → {agente} {}{}",
        modelo.as_deref().map(|m| m.trim_start_matches("opencode-go/")).unwrap_or("predeterminado"),
        esfuerzo.as_deref().map(|e| format!(" ({e})")).unwrap_or_default()
    );
    if desviado {
        explicacion += &format!(" · llevas {uso:.0} % de tu límite de Claude");
    }
    if !motivo.is_empty() {
        explicacion += &format!(" · {motivo}");
    }
    Decision { tipo, modelo, esfuerzo, explicacion }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn decidir_desvia_solo_lo_que_no_es_dificil() {
        let cfg = por_defecto();
        assert_eq!(decidir(&cfg, "codigo", "", 10.0).tipo, Tipo::Claude);
        assert_eq!(decidir(&cfg, "codigo", "", 85.0).tipo, Tipo::OpenCode);
        assert_eq!(decidir(&cfg, "dificil", "", 95.0).tipo, Tipo::Claude);
        assert_eq!(decidir(&cfg, "dificil", "", 95.0).esfuerzo.as_deref(), Some("high"));
        assert_eq!(decidir(&cfg, "trivial", "", 0.0).tipo, Tipo::OpenCode);
        assert_eq!(decidir(&cfg, "ciberseguridad", "", 0.0).tipo, Tipo::HackIA);
        // Un archivo viejo sin la categoría nueva usa la de por defecto.
        let viejo = json!({ "categorias": { "codigo": { "tipo": "claude", "modelo": "sonnet" } } });
        assert_eq!(decidir(&viejo, "ciberseguridad", "", 0.0).modelo.as_deref(), Some("sec"));
    }

    /// Con opencode de verdad: `cargo test -p pandacolmena enrutador -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn clasifica_tareas_reales() {
        let cfg = por_defecto();
        for t in [
            "rediseña el sistema de permisos del daemon para que cada equipo tenga sus propias reglas y audítalo",
            "agrega un botón para exportar la lista de pendientes a CSV",
            "renombra la variable foo a contador en main.rs",
            "compara tauri y gtk4 para una app de escritorio en rust y resume pros y contras",
            "hola, ¿qué hora es en Tokio?",
            "estoy resolviendo una máquina de HackTheBox, analiza este escaneo de nmap y dime por dónde atacar",
        ] {
            let (c, m) = clasificar(&cfg, t).expect("clasificar");
            println!("{t}\n   → {}", decidir(&cfg, &c, &m, 0.0).explicacion);
        }
    }
}
