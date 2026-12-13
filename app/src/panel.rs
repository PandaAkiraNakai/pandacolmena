//! Panel de detalles (derecha) y pendientes de `mem` (pie de la barra lateral).
//! Reúne lo que antes mostraba el mod "tablero" de Claude Code.

use crate::{App, Rc_};
use adw::prelude::*;
use gtk::glib;
use pandacolmena_proto::{Agente, Cliente, Estado, Pendiente, Tipo};

fn seccion(caja: &gtk::Box, titulo: &str) {
    let l = gtk::Label::builder().label(titulo.to_uppercase()).xalign(0.0).build();
    l.add_css_class("seccion");
    caja.append(&l);
}

fn etiqueta(texto: &str, clase: &str) -> gtk::Label {
    let l = gtk::Label::builder()
        .label(texto)
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .build();
    if !clase.is_empty() {
        l.add_css_class(clase);
    }
    l
}

pub fn duracion(seg: u64) -> String {
    match seg {
        s if s < 60 => format!("{s} s"),
        s if s < 3600 => format!("{} min", s / 60),
        s if s < 86400 => format!("{} h {} min", s / 3600, (s % 3600) / 60),
        s => format!("{} d {} h", s / 86400, (s % 86400) / 3600),
    }
}

fn barra(caja: &gtk::Box, nombre: &str, pct: f64, extra: Option<String>) {
    let fila = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    fila.append(&etiqueta(nombre, "detalle"));
    let v = gtk::Label::new(Some(&format!("{pct:.0}%")));
    v.add_css_class("detalle");
    v.set_hexpand(true);
    v.set_xalign(1.0);
    fila.append(&v);
    caja.append(&fila);
    let b = gtk::LevelBar::for_interval(0.0, 100.0);
    b.set_value(pct.clamp(0.0, 100.0));
    b.add_offset_value("bajo", 60.0);
    b.add_offset_value("alto", 85.0);
    b.add_offset_value("lleno", 100.0);
    caja.append(&b);
    if let Some(e) = extra {
        caja.append(&etiqueta(&e, "detalle"));
    }
}

/// Rehace el panel de detalles del agente elegido.
pub fn render(estado: &Rc_) {
    let a = estado.borrow();
    let caja = &a.ui.detalles;
    while let Some(c) = caja.first_child() {
        caja.remove(&c);
    }
    let Some(clave) = a.seleccion else {
        caja.append(&etiqueta("Elige un agente para ver sus detalles.", "vacio"));
        return;
    };
    let Some(ag) = crate::agente(&a, clave) else { return };
    let ahora = pandacolmena_proto::ahora();

    // Cabecera: proyecto, rama, contexto, título, turnos, tiempo y costo.
    let det = a.detalles.get(&clave);
    let proyecto = std::path::Path::new(&ag.carpeta)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "~".into());
    let mut cab = proyecto;
    if let Some(r) = det.and_then(|d| d.rama.as_ref()) {
        cab += &format!("  {r}");
    }
    let t = etiqueta(&cab, "nombre");
    if let Some((nombre, i)) = a.contexto(ag) {
        t.add_css_class(&format!("ctx-{i}-txt"));
        t.set_tooltip_text(Some(&nombre));
    }
    caja.append(&t);
    if let Some(ti) = &ag.titulo {
        caja.append(&etiqueta(ti, ""));
    }
    let mut datos = Vec::new();
    if ag.turnos > 0 {
        datos.push(format!("{} turno{}", ag.turnos, if ag.turnos == 1 { "" } else { "s" }));
    }
    if let Some(d) = ag.turno_desde {
        datos.push(format!("trabajando hace {}", duracion(ahora.saturating_sub(d))));
    } else {
        datos.push(format!("abierto hace {}", duracion(ahora.saturating_sub(ag.creado))));
    }
    if let Some(c) = ag.uso.as_ref().and_then(|u| u.costo_usd) {
        datos.push(format!("US$ {c:.2}"));
    }
    if let Some(e) = &ag.esfuerzo {
        datos.push(format!("effort {e}"));
    }
    caja.append(&etiqueta(&datos.join(" · "), "detalle"));

    // Uso de la sesión y de la semana, y contexto.
    if let Some(u) = &ag.uso {
        if u.contexto_pct.is_some() || u.cinco_h_pct.is_some() || u.siete_d_pct.is_some() {
            seccion(caja, "Uso");
        }
        if let Some(p) = u.contexto_pct {
            barra(caja, "Contexto", p, None);
        }
        let renueva = |r: Option<u64>| r.map(|r| format!("se renueva en {}", duracion(r.saturating_sub(ahora))));
        if let Some(p) = u.cinco_h_pct {
            barra(caja, "Sesión (5 h)", p, renueva(u.cinco_h_renueva));
        }
        if let Some(p) = u.siete_d_pct {
            barra(caja, "Semana (7 d)", p, renueva(u.siete_d_renueva));
        }
    }

    // Tareas (TodoWrite).
    if !ag.tareas.is_empty() {
        let hechas = ag.tareas.iter().filter(|t| t.estado == "completed").count();
        seccion(caja, &format!("Tareas {hechas}/{}", ag.tareas.len()));
        for t in &ag.tareas {
            let (marca, clase) = match t.estado.as_str() {
                "completed" => ("✓", "listo"),
                "in_progress" => ("●", "trabajando"),
                _ => ("○", "iniciando"),
            };
            let f = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let m = gtk::Label::new(Some(marca));
            m.add_css_class(clase);
            m.set_valign(gtk::Align::Start);
            f.append(&m);
            f.append(&etiqueta(&t.texto, if t.estado == "completed" { "detalle" } else { "" }));
            caja.append(&f);
        }
    }

    // Subagentes.
    if !ag.subagentes.is_empty() {
        seccion(caja, "Subagentes");
        for s in &ag.subagentes {
            let f = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let m = gtk::Label::new(Some(if s.activo { "●" } else { "○" }));
            m.add_css_class(if s.activo { "trabajando" } else { "iniciando" });
            m.set_valign(gtk::Align::Start);
            f.append(&m);
            let txt = if s.descripcion.is_empty() { s.tipo.clone() } else { format!("{}: {}", s.tipo, s.descripcion) };
            f.append(&etiqueta(&txt, "detalle"));
            caja.append(&f);
        }
    }

    // Archivos cambiados.
    if let Some(d) = det.filter(|d| !d.archivos.is_empty()) {
        seccion(caja, &format!("Archivos cambiados ({})", d.archivos.len()));
        for l in d.archivos.iter().take(25) {
            caja.append(&etiqueta(l.trim_start(), "mono"));
        }
    }

    // Sesiones recientes de Claude Code en esta carpeta.
    if ag.tipo == Tipo::Claude {
        if let Some(d) = det.filter(|d| !d.sesiones.is_empty()) {
            seccion(caja, "Sesiones recientes");
            for s in &d.sesiones {
                let es_esta = ag.sesion.as_deref() == Some(s.id.as_str());
                let f = gtk::Box::new(gtk::Orientation::Horizontal, 4);
                let textos = gtk::Box::new(gtk::Orientation::Vertical, 0);
                textos.set_hexpand(true);
                let titulo = if s.titulo.is_empty() { "(sin título)".to_string() } else { s.titulo.clone() };
                let l = etiqueta(&titulo, if es_esta { "nombre" } else { "" });
                l.set_ellipsize(gtk::pango::EllipsizeMode::End);
                l.set_wrap(false);
                textos.append(&l);
                let cuando = if es_esta { "esta sesión".to_string() } else { format!("hace {}", duracion(ahora.saturating_sub(s.fecha))) };
                textos.append(&etiqueta(&cuando, "detalle"));
                f.append(&textos);
                if !es_esta {
                    let reanudar = gtk::Button::from_icon_name("media-playback-start-symbolic");
                    reanudar.add_css_class("flat");
                    reanudar.set_tooltip_text(Some("Reanudar en un agente nuevo"));
                    let enl = a.enlaces[clave.0].clone();
                    let (carpeta, id, nombre) = (ag.carpeta.clone(), s.id.clone(), s.titulo.clone());
                    reanudar.connect_clicked(move |_| {
                        enl.enviar(&Cliente::Crear {
                            tipo: Tipo::Claude,
                            carpeta: carpeta.clone(),
                            nombre: Some(nombre.clone()).filter(|n| !n.is_empty()),
                            modelo: None,
                            tarea: None,
                            reanudar: Some(id.clone()),
                            esfuerzo: None,
                        });
                    });
                    let borrar = gtk::Button::from_icon_name("user-trash-symbolic");
                    borrar.add_css_class("flat");
                    borrar.set_tooltip_text(Some("Mandar a la papelera"));
                    let e = estado.clone();
                    let (carpeta, id, titulo) = (ag.carpeta.clone(), s.id.clone(), titulo.clone());
                    borrar.connect_clicked(move |_| papelera(&e, clave.0, carpeta.clone(), id.clone(), titulo.clone()));
                    f.append(&reanudar);
                    f.append(&borrar);
                }
                caja.append(&f);
            }
        }
        if !ag.externo {
            let nueva = gtk::Button::with_label("Nueva sesión en esta carpeta");
            nueva.set_margin_top(8);
            let enl = a.enlaces[clave.0].clone();
            let carpeta = ag.carpeta.clone();
            nueva.connect_clicked(move |_| {
                enl.enviar(&Cliente::Crear {
                    tipo: Tipo::Claude,
                    carpeta: carpeta.clone(),
                    nombre: None,
                    modelo: None,
                    tarea: None,
                    reanudar: None,
                            esfuerzo: None,
                });
            });
            caja.append(&nueva);
        }
    }
    if let Estado::Terminado { codigo } = ag.estado {
        caja.append(&etiqueta(&format!("Terminó{}", codigo.map(|c| format!(" (código {c})")).unwrap_or_default()), "detalle"));
    }
}

fn papelera(estado: &Rc_, maquina: usize, carpeta: String, sesion: String, titulo: String) {
    let d = adw::AlertDialog::new(Some("¿Mandar la sesión a la papelera?"), Some(&format!("«{titulo}». Puedes recuperarla desde la papelera del escritorio.")));
    d.add_responses(&[("cancelar", "Cancelar"), ("borrar", "A la papelera")]);
    d.set_response_appearance("borrar", adw::ResponseAppearance::Destructive);
    d.set_default_response(Some("cancelar"));
    let e = estado.clone();
    d.connect_response(None, move |_, r| {
        if r == "borrar" {
            let a = e.borrow();
            a.enlaces[maquina].enviar(&Cliente::Papelera { carpeta: carpeta.clone(), sesion: sesion.clone() });
            if let Some(clave) = a.seleccion {
                a.enlaces[clave.0].enviar(&Cliente::Detalles { id: clave.1 });
            }
        }
    });
    let v = estado.borrow().ui.ventana.clone();
    d.present(Some(&v));
}

/// Pie de la barra lateral: pendientes de `mem`, con ✓ para marcarlos hechos.
pub fn render_pendientes(estado: &Rc_) {
    let a = estado.borrow();
    let caja = &a.ui.pendientes;
    while let Some(c) = caja.first_child() {
        caja.remove(&c);
    }
    if a.pendientes.is_empty() {
        caja.set_visible(false);
        return;
    }
    caja.set_visible(true);
    let l = gtk::Label::builder().label("PENDIENTES").xalign(0.0).build();
    l.add_css_class("maquina");
    caja.append(&l);
    let hoy = glib::DateTime::now_local().ok();
    for p in a.pendientes.iter().take(8) {
        caja.append(&fila_pendiente(estado, &a, p, hoy.as_ref()));
    }
}

fn fila_pendiente(estado: &Rc_, a: &App, p: &Pendiente, hoy: Option<&glib::DateTime>) -> gtk::Box {
    let f = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    f.add_css_class("pendiente");
    let punto = gtk::Label::new(Some("●"));
    punto.add_css_class("punto");
    punto.add_css_class(match p.prioridad.as_str() {
        "urgente" => "terminado",
        "alta" => "permiso",
        "normal" => "trabajando",
        _ => "iniciando",
    });
    punto.set_valign(gtk::Align::Start);
    punto.set_margin_top(3);
    f.append(&punto);
    let textos = gtk::Box::new(gtk::Orientation::Vertical, 0);
    textos.set_hexpand(true);
    let t = etiqueta(&p.titulo, "");
    t.set_ellipsize(gtk::pango::EllipsizeMode::End);
    t.set_wrap(false);
    t.set_tooltip_text(Some(&p.titulo));
    textos.append(&t);
    let mut info = vec![p.prioridad.clone()];
    if let (Some(v), Some(h)) = (p.vence.as_deref(), hoy) {
        let partes: Vec<i32> = v.get(..10).unwrap_or(v).split('-').filter_map(|x| x.parse().ok()).collect();
        if let [y, m, d] = partes[..] {
            if let Ok(fecha) = glib::DateTime::from_local(y, m, d, 23, 59, 0.0) {
                let dias = (fecha.difference(h).as_seconds() / 86400) as i64;
                info.push(match dias {
                    d if d < 0 => "vencido".to_string(),
                    0 => "vence hoy".into(),
                    1 => "vence mañana".into(),
                    d => format!("vence en {d} d"),
                });
            }
        }
    }
    textos.append(&etiqueta(&info.join(" · "), "detalle"));
    f.append(&textos);
    let hecho = gtk::Button::from_icon_name("object-select-symbolic");
    hecho.add_css_class("flat");
    hecho.set_valign(gtk::Align::Center);
    hecho.set_tooltip_text(Some("Marcar como hecho"));
    let e = estado.clone();
    let (id, titulo) = (p.id, p.titulo.clone());
    let local = a.local;
    hecho.connect_clicked(move |_| {
        let Some(m) = local else { return };
        let d = adw::AlertDialog::new(Some("¿Marcar como hecho?"), Some(&format!("#{id} «{titulo}»")));
        d.add_responses(&[("cancelar", "Cancelar"), ("hecho", "Hecho")]);
        d.set_response_appearance("hecho", adw::ResponseAppearance::Suggested);
        let e2 = e.clone();
        d.connect_response(None, move |_, r| {
            if r == "hecho" {
                e2.borrow().enlaces[m].enviar(&Cliente::PendienteHecho { id });
            }
        });
        let v = e.borrow().ui.ventana.clone();
        d.present(Some(&v));
    });
    f.append(&hecho);
    f
}

/// Pide al daemon los detalles del agente elegido (rama, archivos, sesiones).
pub fn pedir_detalles(a: &App) {
    if let Some((m, id)) = a.seleccion {
        if a.ui.panel.is_visible() {
            a.enlaces[m].enviar(&Cliente::Detalles { id });
        }
    }
}

/// ¿El agente es Claude con terminal propia? (los selectores de modelo y effort solo sirven ahí)
pub fn controlable(ag: &Agente) -> bool {
    // Solo esperando tu mensaje: en un permiso o una pregunta, el Enter de «/model» respondería.
    ag.tipo == Tipo::Claude && !ag.externo && ag.estado == Estado::Listo
}
