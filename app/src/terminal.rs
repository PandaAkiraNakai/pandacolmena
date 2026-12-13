//! Terminales VTE sin PTY propio: lo que muestra el agente llega del daemon (`feed`) y lo que
//! escribes sale por la señal `commit` hacia el daemon.

use crate::conexion::Enlace;
use pandacolmena_proto::Cliente;
use gtk::{gdk, glib, pango, prelude::*};
use std::cell::Cell;
use std::rc::Rc;
use vte::prelude::*;

/// Colores de kitty que genera Noctalia (`~/.config/kitty/themes/noctalia.conf`).
fn paleta() -> Option<(gdk::RGBA, gdk::RGBA, Vec<gdk::RGBA>)> {
    let home = std::env::var("HOME").ok()?;
    let txt = std::fs::read_to_string(format!("{home}/.config/kitty/themes/noctalia.conf")).ok()?;
    let mut fg = None;
    let mut bg = None;
    let mut colores = vec![None; 16];
    for l in txt.lines() {
        let mut p = l.split_whitespace();
        let (Some(k), Some(v)) = (p.next(), p.next()) else { continue };
        let Ok(c) = gdk::RGBA::parse(v) else { continue };
        match k {
            "foreground" => fg = Some(c),
            "background" => bg = Some(c),
            _ => {
                if let Some(n) = k.strip_prefix("color").and_then(|n| n.parse::<usize>().ok()) {
                    if n < 16 {
                        colores[n] = Some(c);
                    }
                }
            }
        }
    }
    let colores: Option<Vec<_>> = colores.into_iter().collect();
    Some((fg?, bg?, colores?))
}

pub fn nueva(enlace: Enlace, id: u32) -> vte::Terminal {
    let t = vte::Terminal::new();
    t.set_hexpand(true);
    t.set_vexpand(true);
    t.set_scrollback_lines(20_000);
    t.set_scroll_on_output(false);
    t.set_scroll_on_keystroke(true);
    t.set_mouse_autohide(true);
    t.set_allow_hyperlink(true);
    t.set_font(Some(&pango::FontDescription::from_string("monospace 11")));
    if let Some((fg, bg, colores)) = paleta() {
        let refs: Vec<&gdk::RGBA> = colores.iter().collect();
        let bg = if crate::negro_absoluto() { gdk::RGBA::BLACK } else { bg };
        t.set_colors(Some(&fg), Some(&bg), &refs);
    }

    // Lo que escribes (teclado, pegar, ratón y rueda del touchpad, aunque la terminal no tenga el
    // foco) va al agente. Las respuestas que VTE da sola a las consultas que vienen en el historial
    // (al adjuntarse) no son tuyas y no se mandan.
    let e = enlace.clone();
    t.connect_commit(move |_, texto, _| {
        if es_respuesta_automatica(texto) {
            return;
        }
        e.datos(id, texto.as_bytes())
    });

    // Último tamaño que esta terminal informó (para reconocer el eco del daemon).
    let ultimo = Rc::new(Cell::new((0i64, 0i64)));
    unsafe {
        t.set_data("pc-ultimo", ultimo.clone());
    }

    // Al volver a esta terminal (clic o foco) recupera su tamaño, si el celular la había tomado.
    // Solo una vez adjuntada (antes no mira y el daemon la ignoraría).
    let foco = gtk::EventControllerFocus::new();
    {
        let (e, tw, ultimo) = (enlace.clone(), t.downgrade(), ultimo.clone());
        foco.connect_enter(move |_| {
            if let Some(t) = tw.upgrade() {
                let (c, f) = (t.column_count(), t.row_count());
                if ultimo.get() != (0, 0) && t.is_mapped() && c > 1 && f > 1 {
                    e.enviar(&Cliente::Tamano { id, cols: c as u16, filas: f as u16, movil: false });
                }
            }
        });
    }
    t.add_controller(foco);

    // El foco sigue al mouse: al pasar el puntero sobre la terminal, lo que escribes va al agente
    // sin tener que hacer clic (si no, se queda en la barra lateral donde lo elegiste).
    let movimiento = gtk::EventControllerMotion::new();
    {
        let tw = t.downgrade();
        movimiento.connect_enter(move |_, _, _| {
            if let Some(t) = tw.upgrade() {
                if !t.has_focus() {
                    t.grab_focus();
                }
            }
        });
    }
    t.add_controller(movimiento);

    // Copiar y pegar: Ctrl+Shift+C / Ctrl+Shift+V (antes de que la tecla llegue al agente).
    // Con agentes que usan el mouse (OpenCode, Claude), para seleccionar texto de la terminal se
    // arrastra con Shift; o se selecciona en el agente, que copia solo (ver `portapapeles_osc52`).
    let teclas = gtk::EventControllerKey::new();
    teclas.set_propagation_phase(gtk::PropagationPhase::Capture);
    {
        let tw = t.downgrade();
        teclas.connect_key_pressed(move |_, tecla, _, mods| {
            let Some(t) = tw.upgrade() else { return glib::Propagation::Proceed };
            let ctrl_shift = mods.contains(gdk::ModifierType::CONTROL_MASK) && mods.contains(gdk::ModifierType::SHIFT_MASK);
            if ctrl_shift && matches!(tecla, gdk::Key::C | gdk::Key::c) {
                t.copy_clipboard_format(vte::Format::Text);
                return glib::Propagation::Stop;
            }
            if ctrl_shift && matches!(tecla, gdk::Key::V | gdk::Key::v) {
                t.paste_clipboard();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
    }
    t.add_controller(teclas);

    // Clic derecho: menú con Copiar y Pegar.
    let menu = gtk::gio::Menu::new();
    menu.append(Some("Copiar"), Some("terminal.copiar"));
    menu.append(Some("Pegar"), Some("terminal.pegar"));
    let acciones = gtk::gio::SimpleActionGroup::new();
    {
        let tw = t.downgrade();
        let copiar = gtk::gio::SimpleAction::new("copiar", None);
        copiar.connect_activate(move |_, _| {
            if let Some(t) = tw.upgrade() {
                t.copy_clipboard_format(vte::Format::Text);
            }
        });
        acciones.add_action(&copiar);
        let tw = t.downgrade();
        let pegar = gtk::gio::SimpleAction::new("pegar", None);
        pegar.connect_activate(move |_, _| {
            if let Some(t) = tw.upgrade() {
                t.paste_clipboard();
            }
        });
        acciones.add_action(&pegar);
    }
    t.insert_action_group("terminal", Some(&acciones));
    let emergente = gtk::PopoverMenu::from_model(Some(&menu));
    emergente.set_parent(&t);
    emergente.set_has_arrow(false);
    let derecho = gtk::GestureClick::new();
    derecho.set_button(gdk::BUTTON_SECONDARY);
    derecho.set_propagation_phase(gtk::PropagationPhase::Capture);
    {
        let (tw, emergente) = (t.downgrade(), emergente.clone());
        derecho.connect_pressed(move |g, _, x, y| {
            if tw.upgrade().is_none() {
                return;
            }
            emergente.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
            emergente.popup();
            g.set_state(gtk::EventSequenceState::Claimed);
        });
    }
    t.add_controller(derecho);
    // El menú cuelga de la terminal: se suelta al destruirla (al cambiar de agente se recrea).
    t.connect_destroy(move |_| emergente.unparent());

    // Tamaño: se informa al daemon cuando cambia (columnas × filas).
    let tw = t.downgrade();
    glib::timeout_add_local(std::time::Duration::from_millis(250), move || {
        let Some(t) = tw.upgrade() else { return glib::ControlFlow::Break };
        if t.is_mapped() {
            let tam = (t.column_count(), t.row_count());
            if tam != ultimo.get() && tam.0 > 1 && tam.1 > 1 {
                if ultimo.get() == (0, 0) {
                    enlace.enviar(&Cliente::Adjuntar { id, cols: tam.0 as u16, filas: tam.1 as u16, movil: false });
                } else {
                    enlace.enviar(&Cliente::Tamano { id, cols: tam.0 as u16, filas: tam.1 as u16, movil: false });
                }
                ultimo.set(tam);
            }
        }
        glib::ControlFlow::Continue
    });
    t
}

/// Último tamaño que la terminal le informó al daemon.
pub fn ultimo_tamano(t: &vte::Terminal) -> (i64, i64) {
    unsafe { t.data::<Rc<Cell<(i64, i64)>>>("pc-ultimo").map(|p| p.as_ref().get()).unwrap_or((0, 0)) }
}

/// Respuestas que la terminal genera sola (atributos del dispositivo, posición del cursor, colores…).
fn es_respuesta_automatica(texto: &str) -> bool {
    use std::sync::OnceLock;
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(r"^(\x1b\[[?>]?[\d;]*[cRnt]|\x1b\[\?[\d;]*\$y|\x1bP[^\x1b]*\x1b\\|\x1b\][^\x07\x1b]*(\x07|\x1b\\))+$").unwrap()
    });
    re.is_match(texto)
}

/// Lo que el agente copia con OSC 52 (`ESC ] 52 ; c ; <base64> BEL`): VTE no lo maneja, así que la
/// app lo pone en tu portapapeles. Es lo que hace OpenCode al seleccionar texto con el mouse.
pub fn portapapeles_osc52(t: &vte::Terminal, datos: &[u8]) {
    let mut i = 0;
    while let Some(p) = datos[i..].windows(5).position(|w| w == b"\x1b]52;") {
        let ini = i + p + 5;
        let resto = &datos[ini..];
        let fin = resto.iter().position(|&b| b == 0x07).or_else(|| resto.windows(2).position(|w| w == b"\x1b\\"));
        let Some(fin) = fin else { return };
        let cuerpo = String::from_utf8_lossy(&resto[..fin]).to_string();
        i = ini + fin;
        // «c;<base64>» (o «p;…»); «?» es una consulta del agente y no se responde.
        let Some((_, b64)) = cuerpo.split_once(';') else { continue };
        if b64 == "?" || b64.is_empty() {
            continue;
        }
        let bytes = glib::base64_decode(b64);
        if let Ok(texto) = String::from_utf8(bytes) {
            t.clipboard().set_text(&texto);
        }
    }
}
