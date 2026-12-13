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

    // Lo que escribes (teclado, pegar, ratón) va al agente.
    let e = enlace.clone();
    t.connect_commit(move |_, texto, _| e.datos(id, texto.as_bytes()));

    // Al volver a esta terminal (clic o foco) recupera su tamaño, si el celular la había tomado.
    let foco = gtk::EventControllerFocus::new();
    {
        let (e, tw) = (enlace.clone(), t.downgrade());
        foco.connect_enter(move |_| {
            if let Some(t) = tw.upgrade() {
                let (c, f) = (t.column_count(), t.row_count());
                if c > 1 && f > 1 {
                    e.enviar(&Cliente::Tamano { id, cols: c as u16, filas: f as u16, movil: false });
                }
            }
        });
    }
    t.add_controller(foco);

    // Tamaño: se informa al daemon cuando cambia (columnas × filas).
    let ultimo = Rc::new(Cell::new((0i64, 0i64)));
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
