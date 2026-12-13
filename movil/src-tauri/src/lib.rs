//! PandaColmena móvil: el celular no corre ninguna IA. Se conecta por SSH (Tailscale SSH) a la
//! laptop y a la torre, abre `pandacolmenad puente` en cada una y habla el mismo protocolo que la
//! app de escritorio. La interfaz es web (xterm.js para las terminales de los agentes).

mod conexion;

/// Registro propio (MagicOS no deja leer logcat): `files/registro.txt` dentro de la app.
pub fn registrar(texto: &str) {
    use std::io::Write;
    let dir = "/data/data/io.pandacolmena.movil/files";
    let _ = std::fs::create_dir_all(dir);
    let ruta = format!("{dir}/registro.txt");
    if std::fs::metadata(&ruta).map(|m| m.len() > 256 * 1024).unwrap_or(false) {
        let _ = std::fs::remove_file(&ruta);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&ruta) {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let _ = writeln!(f, "[{t}] {texto}");
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    std::panic::set_hook(Box::new(|info| {
        registrar(&format!("PÁNICO: {info}\n{}", std::backtrace::Backtrace::force_capture()));
    }));
    registrar("inicio");
    tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .manage(conexion::Estado::default())
        .setup(|app| {
            // Android 13+: los avisos necesitan permiso explícito.
            use tauri_plugin_notification::NotificationExt;
            registrar("setup: pidiendo permiso de avisos");
            let r = app.notification().request_permission();
            registrar(&format!("setup: permiso de avisos → {r:?}"));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            conexion::conectar,
            conexion::enviar,
            conexion::datos,
            conexion::visible,
        ])
        .run(tauri::generate_context!())
        .expect("no se pudo iniciar PandaColmena");
}
